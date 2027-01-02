// ZCode 式会话详情页（M3 Task 8，P9 前端）：
// - 运行中：thinking / tool-call 默认折叠可展开（wire collapsed 字段语义），
//   assistant 正文直接渲染（markdown + 代码高亮）；
// - 会话 status ∈ idle/finished（总结模式）：过程消息（thinking / tool-call /
//   tool-result）与非最终 assistant 一律自动折叠，只显最后一条 assistant 总结，
//   均可手动展开；
// - 消息正文中的已知文件路径（/session-files 提取结果）渲染为可点链接 → 文件预览；
// - 「加载更早消息」按钮以更大 limit 整页重拉（Task 8 裁决：M3 用按钮替代无限
//   滚动，YAGNI——避免滚动位置管理复杂度）；
// - SSE transition 仍不驱动详情页的**消息内容**（M3 范围裁决不变；内容走 10s
//   轮询），但会话**状态**随既有看板轮询数据保持同步（T1 活状态流：App 的
//   selected 按 id 对齐 Board 数据——红卡与总结模式随状态自动切换，无需重进页面）；
//   页面可见时每 10s 静默轮询
//   刷新会话内容（F6 评审裁决：hidden 暂停、恢复可见立即补刷，页头刷新按钮保留）。
//   轮询刷新仅在「贴底」（距底 <120px）时自动跟随落底，上翻阅读历史不被动拽回
//   （P2-B 评审修复）；首次加载与手动刷新仍无条件落底。
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { currentPairingEpoch, isPairingEpochCurrent, subscribePairingEpoch } from "./pairing-epoch";
import type { ReactNode, Ref } from "react";
import type { PublicNativeView } from "./opencodeNativeApi";
import {
  ArrowDownToLine,
  ArrowLeft,
  ArrowUpToLine,
  ChevronDown,
  ChevronRight,
  FoldVertical,
  ExternalLink,
  PanelLeft,
  RotateCw,
  UnfoldVertical,
  X,
} from "lucide-react";
import QuestionDock from "./QuestionDock";
import i18n from "@/i18n";
import { displaySessionTitle } from "@/lib/sessionWindow";
import {
  windowsCodexTextDiagnosticCopy,
  windowsCodexTextEnvironmentCopy,
  windowsCodexTextPreferenceCopy,
  windowsCodexTextPresentationCopy,
  windowsCodexTextReasonCopy,
} from "@/lib/codex-windows-text-status";
import { currentRemotePreferences, subscribeRemotePreferences } from "./remote-preferences";
import ApproveCard from "./ApproveCard";
import PlanFeedbackBar from "./PlanFeedbackBar";
import {
  collapsedLabel,
  isProcessKind,
  nativeProcessKeys,
  isProcessFoldable,
  stableMessageKeys,
} from "./message-fold";
import TurnActivityGroup, { CommandExecutionCard } from "./TurnActivityGroup";
import { CopyButton } from "./CopyableTextBlock";
import { useMessageRenderers } from "./message-render";
import SubagentChips from "./SubagentChips";
import SubagentDetail from "./SubagentDetail";
import SubagentList from "./SubagentList";

/** 与后端 `subagent_message_source`（`remote/mod.rs`）对齐的子代理详情支持列表；
 *  未接入详情源的工具隐藏运行中 chip，避免用户点击后只看到「暂不支持查看详情」。 */
const SUBAGENT_DETAIL_SUPPORTED_AGENTS = new Set(["claude", "dsh"]);
import QuestionCard from "./QuestionCard";
import DshSessionSettings from "./DshSessionSettings";
import { useDshTurnControl } from "./useDshTurnControl";
import DshApprovalCard from "./DshApprovalCard";
import { useDshSessionQuestions } from "./DshSessionQuestions";
// Codex Desktop IPC：原生投影接管内容源与交互卡（Codex APP 会话）
import CodexQueuePanel from "./CodexQueuePanel";
import PendingRequestCard, { CodexAvailabilityBanner } from "./PendingRequestCard";
import AsyncQuestionGroupCard from "./AsyncQuestionGroupCard";
import CodexOperationToolbar from "./CodexOperationToolbar";
import CodexAdaptSheet from "./CodexAdaptSheet";
import { codexAxStatusCopy } from "./codex-ax-status";
import QuestionSkipControls from "./QuestionSkipControls";
import {
  fetchCodexAdaptStatus,
  fetchCodexStopEscape,
  isStopAttempt,
  updateCodexAdaptSettings,
  type CodexAsyncQuestionView,
  type ProjectedMessage,
  type StopEscapeInfo,
  type ThreadProjection,
} from "./codexIpcApi";
import {
  groupIdentityKey,
  type GroupDisplayView,
  type QuestionDisplayDecision,
  type QuestionDisplayGroupView,
  type QuestionSkipBodyObservation,
  type QuestionSkipUnifiedFact,
} from "./codexQuestionSkipApi";
import {
  buildQuestionSkipFactsSnapshot,
  getAcceptedQuestionSkipReceipts,
  subscribeAcceptedQuestionSkipReceipts,
} from "./questionSkipOperations";
import {
  retainCapabilityDisplay,
  sameDisplayCache,
  type CapabilityDisplayCache,
} from "./codexCapabilityDisplay";
import AnswerBubble from "./AnswerBubble";
import ProjectedArtifacts, { buildArtifactMessageContexts } from "./ProjectedArtifacts";
import useArtifactImages from "./useArtifactImages";
import useCodexThread from "./useCodexThread";
import useDelayedUnsupported from "./useDelayedUnsupported";
import { useViewportKind } from "./useViewportKind";
import type { ViewportKind } from "./viewport";
import {
  bindWorkspaceSend,
  createWorkspaceStore,
  validatePreview,
  workspaceKey,
  type SerializablePreview,
  type WorkspacePatch,
  type WorkspacePendingSend,
  type WorkspaceSendBinding,
  type WorkspaceState,
} from "./workspace-state";
import type { PendingAttachment } from "./attachments";
import useArtifactJump, {
  ARTIFACT_JUMP_MAX_PAGES,
  type ArtifactJumpFailure,
  type ArtifactJumpHit,
  type ArtifactJumpState,
} from "./useArtifactJump";
import {
  artifactJumpTargetOf,
  buildArtifactFileView,
  type ArtifactAddress,
  type ArtifactJumpTarget,
} from "./artifact-links";
import { boundedCodexHistoryWindow } from "./codex-history";
import BookmarkBar from "./BookmarkBar";
import FilePanel, { type FilePanelEntry } from "./FilePanel";
import FilePreview from "./FilePreview";
import MessageComposer, { type ComposerDraftRequest } from "./MessageComposer";
import { OpenCodeWindowDetachedContext } from "./OpenCodeNativePanel";
import ZcodeControlPanel from "./ZcodeControlPanel";
// T05：页面共享停止控制器（composer 主按钮/紧凑入口与队列面板打断共用同一实例）
import { useCodexTurnControl, type CodexTurnControl } from "./useCodexTurnControl";
import { useWindowsCodexStop } from "./useWindowsCodexStop";
import { subscribeWindowsCallerStop } from "./windowsStopObservation";
import {
  WindowsCodexStopConfirmation,
  WindowsCodexStopStatus,
  WindowsCodexStopAttemptCard,
} from "./WindowsCodexStopPanel";
import { CodexReadonlyPendingCard } from "./CodexReadonlyPendingCard";
import type { PendingCardSnapshot } from "./codexIpcApi";
import DshInlineMedia from "./DshInlineMedia";
import type { DshMediaReference, DshModelSummary } from "./api";
import PreviewModeSwitcher, { type PreviewMode } from "./PreviewModeSwitcher";
import SplitHandle from "./SplitHandle";
import {
  ApiError,
  currentConfirmedHostId,
  currentHostPlatform,
  consoleEntryErrorCopy,
  fetchSessionFiles,
  fetchSessionMessages,
  fetchSessionSubagents,
  type SessionFileEntry,
  type FileReadRejection,
  fileReadRejection,
  type SessionMessage,
  type SubagentView,
  type SendInfo,
  fetchConsoleEntry,
} from "./api";
import { STATUS_DOT_COLOR, TOOL_LABEL_KEYS, sessionIdentityKey } from "./board-logic";
import {
  addBookmark,
  bookmarkPreview,
  clearBookmarks,
  ensureBootId,
  listBookmarks,
  messageAnchor,
  removeBookmark,
  restoreBookmarks,
  BOOKMARK_LIMIT,
  type Bookmark,
} from "./bookmarks";
import type { Session } from "@/types/session";

/** 单次拉取条数（与后端 session-messages 默认 limit 一致） */
const PAGE_LIMIT = 200;
/** 后端 limit clamp 上限：到达后不再提供「加载更早消息」 */
const MAX_LIMIT = 1000;
/** F6：详情页轮询周期（页面可见时每 10s 静默刷新会话内容） */
const DETAIL_REFRESH_MS = 10_000;
/** P2-B（评审修复批）：轮询「贴底跟随」判定阈值——数据落地前采样，距底小于该值
 *  （px）视为贴底，轮询刷新才自动跟随落底；上翻阅读（距底 ≥ 阈值）时轮询刷新
 *  不改变滚动位置（首次加载 / 手动刷新不受此阈值约束，仍无条件落底） */
const POLL_FOLLOW_THRESHOLD_PX = 120;

/** 竖屏分屏（split）对话列最小高度保护（2026-09-20 用户裁决）：换位后对话列
 *  在底部、composer 占其底端——没有下限的话文件栏拖到 85% 时消息区会被压没。
 *  文件栏侧同步加 maxHeight = 100% - 该值，两处同源（常量单点） */
const SPLIT_CONVERSATION_MIN_PX = 120;

/** T06：工作区外壳呈现参数（App 持有六种组合与档位）。
 *  缺省 = 既有独立详情页布局（顶层 header + 自带 split/fullscreen 分支），
 *  既有测试与独立渲染路径语义不变；传入时由外壳决定乙/丙可见性，两栏恒为
 *  左右并排；对话与详情子树始终挂载，布局切换不丢草稿/滚动/预览目标。
 *  UI-2（2026-12-02）：删除「乙丙上下」与「全屏阅读」——独立阅读改由
 *  布局组合「仅详情」（丙）承接，不再有第二套 fullscreen 呈现。 */
export interface SessionDetailPresentation {
  /** 乙（对话）是否可见 */
  conversation: boolean;
  /** 丙（文件/子代理详情）是否可见 */
  detail: boolean;
}

export interface WindowHeader {
  key: string;
  project: string;
  unknown: boolean;
  status: Session["status"];
}

interface SessionDetailBaseProps {
  onWindowHeaderChange?: (header: WindowHeader | null) => void;
  /** 完整会话对象（Task 8 裁决：详情页需要 status 判定自动折叠、projectName 页头、
   *  agentType；比传 id+agentType 再反查简单） */
  session: Session;
  /** 返回看板（工作区外壳下为统一返回：丙→乙、其余→甲） */
  onBack: () => void;
  /** T05：工作区状态键（`<主机 scope>|<agentType>:<id>`）。App 持有唯一 store；
   *  缺省时本组件内建临时 store（独立渲染 / 既有测试路径），状态仍按会话身份隔离
   *  但不跨组件卸载存活。 */
  workspaceKey?: string;
  workspaceSendBinding?: WorkspaceSendBinding;
  /** **C07**：App 已确认的稳定 hostId（冻结进未决发送供重挂只读核对）。 */
  expectedHostId?: string;
  /** T06：工作区外壳呈现（缺省时保持既有独立详情布局） */
  presentation?: SessionDetailPresentation;
  /** T06：请求显示丙（点文件链接/子代理/文件面板）；外壳据此展开布局 */
  onRequestDetail?: () => void;
  /** T06：请求显示乙（定位/返回消息时乙被丙替换）；外壳据此回到含乙的组合 */
  onRequestConversation?: () => void;
  /** T06：主动收起丙（关预览/文件面板）；外壳据此回到不含丙的组合 */
  onHideDetail?: () => void;
  /** T06 修复：对话/发送区是否需要用户处理（不可注入、发送失败或结果未知）。
   *  外壳据此在乙隐藏时强调「进入对话」入口；可选，缺省不改变既有行为。 */
  onConversationAttentionChange?: (attention: boolean) => void;
  /** C11：工作区顶栏「过程」快捷键信号——每次自增触发一次展开/收起全部可见过程。 */
  processToggleSignal?: number;
  /** C11：向工作区顶栏报告过程快捷键状态（无过程 / 是否全部收起）。 */
  onProcessControlChange?: (state: { available: boolean; allCollapsed: boolean }) => void;
  /** C11：工作区顶栏「刷新对话」信号——每次自增触发一次重拉。 */
  refreshSignal?: number;
  /** B1：原窗口已关闭、当前为只读恢复态（由 App 在找不到活匹配时置位）。 */
  windowDetached?: boolean;
  windowReadEpoch?: number;
  /** B1：逐窗重选成功后通知 App 用同 id + 新 windowIdentity 的 live 行替换 selected。 */
  onWindowIdentityChanged?: (newWindowIdentity: string) => void;
  /** 兼容测试夹具：按会话键持有的草稿与队列回填稿（无外部 workspace store 时生效）。 */
  composerDrafts?: Record<string, { text: string; revision: number }>;
  onComposerDraftsChange?: import("react").Dispatch<
    import("react").SetStateAction<Record<string, { text: string; revision: number }>>
  >;
  editDrafts?: Record<string, ComposerDraftRequest[]>;
  onEditDraftsChange?: import("react").Dispatch<
    import("react").SetStateAction<Record<string, ComposerDraftRequest[]>>
  >;
  isEditDraftConsumed?: (sessionKey: string, actionId: string) => boolean;
  onEditDraftConsumed?: (sessionKey: string, actionId: string) => void;
}

/** T05：工作区数据必须是「快照 + 写回」成对出现（union 拒绝半套 props）。
 *  运行时再兜底一次：只传一半时两者都忽略，退回内建 store。
 *  F04：草稿写入必须走专用入口（版本前移 + 条件清稿由 store 现读现判），
 *  与 workspace 快照/通用写回一起成对提供。 */
type SessionDetailWorkspaceProps =
  | {
      workspace?: undefined;
      onWorkspaceChange?: undefined;
      onDraftChange?: undefined;
      onClearSubmittedDraft?: undefined;
      onAttachmentsChange?: undefined;
      onClearSubmittedAttachments?: undefined;
      onPendingSendChange?: undefined;
    }
  | {
      /** 当前会话的工作区快照（草稿 / 阅读锚点 / 预览目标 / 文件筛选 / 比例） */
      workspace: WorkspaceState;
      /** 写回当前会话工作区状态（不可变 patch；App 侧按 key 隔离）。
       *  **不含草稿**——草稿走 onDraftChange / onClearSubmittedDraft。 */
      onWorkspaceChange: (patch: WorkspacePatch) => void;
      /** F04：草稿专用写入口（App 侧按当前 workspaceKey 绑定 store.setDraft） */
      onDraftChange: (value: string | ((prev: string) => string)) => void;
      /** F04：发送回执的条件清稿（提交时冻结的 draftVersion 交给 store 现读现判） */
      onClearSubmittedDraft: (submittedVersion: number) => void;
      /** C07：附件批次专用写入口（可选；缺省用内建 store 兜底）。 */
      onAttachmentsChange?: (
        value: PendingAttachment[] | ((prev: PendingAttachment[]) => PendingAttachment[])
      ) => void;
      /** C07：送达后只清实际提交的附件 ID（可选）。 */
      onClearSubmittedAttachments?: (ids: readonly string[]) => void;
      /** C07：未决 Codex 发送身份写入（可选）。 */
      onPendingSendChange?: (pending: WorkspacePendingSend | null) => void;
    };

type SessionDetailProps = SessionDetailBaseProps & SessionDetailWorkspaceProps;

/** 预览区状态（T1 sheet 化，2026-10-09：原 list/file/subagent 三形联合的等价重构
 *  ——三形收敛为「看板 sheet + sheet 内选中态」）：
 *  - sheet：当前看板（文件 / 子 Agent 两看板平级，顶栏 sheet 钮切换）；
 *  - open：sheet 内选中态——none = 看板态；file = 单文件预览（files sheet 的二级）；
 *    subagent = 子 agent 详情（subagents sheet 的二级，活跃=实时预览自动刷新 /
 *    不活跃=定格快照）；
 *  - mode：预览布局三态（唯一切换器在顶栏 sheet bar，S5 裁决）；
 *  - backToList：open 项来源标记（从看板进入 → 内容页头显示返回按钮，
 *    从消息正文链接 / chip 直达进入 → 无返回按钮，既有行为不变）；
 *  - openSeq：显式打开计数（Task 6）——同一路径内容已变、预览仍开着时再点一次
 *    也会重读当前文件。宽窄屏/布局切换不是新的打开，不递增。
 *
 *  T05：结构原样提升到 workspace-state 的 SerializablePreview（全部字段可序列化），
 *  本页只保留同形别名——预览目标跨「返回看板 / 切会话」存活。
 */
type PreviewState = SerializablePreview;

/** 该方向的**默认布局**（2026-10-27 用户裁决 U2/U3）：
 *  - 横屏（宽 > 高 × 1.2）→ 左消息 + 右文件窗格，即 files sheet 看板态 + 左右分屏；
 *  - 竖屏 → 聊天框（null = 不渲染任何预览窗格，与既有默认一致）。
 *  纯函数、每次返回新字面量：内部不发请求也不订阅，可在 useState 的 lazy initializer
 *  里安全地跑两次（StrictMode 双调）。openSeq 归零——旋转不是「显式打开」。 */
function defaultPreviewFor(kind: ViewportKind): PreviewState | null {
  if (kind !== "landscape") return null;
  return {
    sheet: "files",
    open: { kind: "none" },
    mode: "split-h",
    backToList: false,
    openSeq: 0,
  };
}

/** 拉取失败态：status=null 表示网络层异常（无 HTTP 状态可读） */
interface LoadError {
  status: number | null;
}

/** 实际正文页请求的身份；序号区分同一页宽的失败与后续重试。 */
interface MessagePageRead {
  identity: string;
  requestedLimit: number;
  serial: number;
}

// ============================================================
// 纯函数小件（组件外，独立可测）
// ============================================================

// collapsedLabel / isProcessKind 迁至 ./message-fold（2026-09-20 归档详情对齐批，
// 纯搬家零语义变化——归档页共用同一套摘要文案与过程 kind 判定）

// sortedPaths / linkifyMarkdown / linkifySegments / extractPlanBody 与渲染器
// （renderMarkdown / renderLinkifiedText / renderBody）迁至 ./message-render
// （2026-10-09 观察台 T6，纯搬家零语义变化——子 agent 详情共用同一套渲染）

/** 贴底判定（P2-B）：距底距离（scrollHeight - scrollTop - clientHeight）落在
 *  阈值窗口内即贴底。轮询 tick 刷新前对消息滚动容器采样一次，作为该次刷新
 *  数据落地后是否跟随落底的依据 */
function isNearBottom(el: HTMLDivElement): boolean {
  return el.scrollHeight - el.scrollTop - el.clientHeight < POLL_FOLLOW_THRESHOLD_PX;
}

/** 「跳到最新」按钮显隐阈值：距底超过该值才出现——贴底阅读时它是纯噪声 */
export const JUMP_SHOW_THRESHOLD_PX = 240;

/** Task 7：命中高亮时长（毫秒）——命中消息与节点短暂高亮约两秒后清理。 */
export const ARTIFACT_JUMP_HIGHLIGHT_MS = 2000;
/** Task 7：命中后等待目标 DOM 可用的上限（更早页合并后列表重渲染的短窗口）。 */
export const ARTIFACT_JUMP_DOM_WAIT_MS = 1000;
/** C09：折叠定位「先揭示、后滚动」的等待帧数（段展开后 React 提交 + 布局的短窗口）。 */
export const SCROLL_REVEAL_MAX_FRAMES = 30;

/** 命中节点在消息内的 DOM 定位：附件按 artifactId、正文按 data-file-path，
 *  同消息多处命中取**最后一个**节点（与纯函数 findLastFileReference 的语义一致）。 */
function jumpHitNode(messageEl: HTMLElement, hit: ArtifactJumpHit): HTMLElement | null {
  let attribute: "data-artifact-id" | "data-file-path";
  let value: string;
  if (hit.via === "artifact" && hit.artifactId !== null) {
    attribute = "data-artifact-id";
    value = hit.artifactId;
  } else if (hit.path !== null) {
    attribute = "data-file-path";
    value = hit.path;
  } else {
    return null;
  }
  const candidates = [...messageEl.querySelectorAll<HTMLElement>(`[${attribute}]`)].filter(
    (el) => el.getAttribute(attribute) === value
  );
  if (candidates.length === 0) return null;
  const hasFragment = hit.fragment !== null && hit.fragment !== "";
  const fragmentMatches = (el: HTMLElement) =>
    el.getAttribute("data-file-fragment") === hit.fragment ||
    el.getAttribute("data-tuvis-fragment") === hit.fragment ||
    el.getAttribute("data-fragment") === hit.fragment;
  const indexed = candidates.filter((el) => el.hasAttribute("data-node-index"));
  if (hit.via === "body" && indexed.length > 0) {
    // 现场有节点身份时必须同时匹配片段；不把不一致的精确证据降级为猜测。
    const exact = indexed.find(
      (el) =>
        el.getAttribute("data-node-index") === String(hit.nodeIndex) &&
        (!hasFragment || fragmentMatches(el))
    );
    if (exact) return exact;
    // 脚注等旧渲染节点可能没有序号，只能在无精确身份的候选中降级。
    const unindexed = candidates.filter((el) => !el.hasAttribute("data-node-index"));
    const legacy = hasFragment ? unindexed.filter(fragmentMatches) : unindexed;
    return legacy[legacy.length - 1] ?? null;
  }
  if (hasFragment) {
    const matches = candidates.filter(fragmentMatches);
    return matches[matches.length - 1] ?? null;
  }
  return candidates[candidates.length - 1];
}

/** 同一正式消息可能拆为思考、正文等多行。只在所有行里恰有一个链接匹配时定位。 */
function nativeFileNode(area: HTMLElement | null, address: ArtifactAddress) {
  const matches = [...(area?.querySelectorAll<HTMLElement>("[data-native-id]") ?? [])]
    .filter((row) => row.dataset.nativeId === address.messageId)
    .flatMap((row) =>
      [...row.querySelectorAll<HTMLElement>("button[data-file-path]")]
        .filter(
          (node) =>
            node.dataset.filePath === address.path &&
            (node.dataset.fileFragment ?? "") === (address.fragment ?? "") &&
            (address.nodeIdentity?.nodeIndex === undefined ||
              node.dataset.nodeIndex === String(address.nodeIdentity.nodeIndex))
        )
        .map((node) => ({ row, node }))
    );
  return matches.length === 1 ? matches[0] : null;
}

/** 定位状态文案（搜索/命中/范围内未命中/到头/失败各自成文；失败不伪装未命中）。 */
function artifactJumpText(state: ArtifactJumpState): string {
  switch (state.phase) {
    case "searching":
      return i18n.t("mobile.artifacts.locate.searching", {
        pages: state.pages,
        max: ARTIFACT_JUMP_MAX_PAGES,
      });
    case "hit":
      return i18n.t("mobile.artifacts.locate.hit", { page: state.hit?.page ?? state.pages });
    case "miss":
      return i18n.t("mobile.artifacts.locate.miss");
    case "end":
      return i18n.t("mobile.artifacts.locate.end");
    case "failed":
      return artifactJumpFailureText(state.failure);
    default:
      return "";
  }
}

function artifactJumpFailureText(failure: ArtifactJumpFailure | null): string {
  switch (failure?.kind) {
    case "history_incomplete":
      return i18n.t("mobile.artifacts.locate.failure.historyIncomplete");
    case "cursor_invalid":
      return i18n.t("mobile.artifacts.locate.failure.cursorInvalid");
    case "generation_invalid":
      return i18n.t("mobile.artifacts.locate.failure.generationInvalid");
    case "load_failed":
    default:
      return i18n.t("mobile.artifacts.locate.failure.loadFailed");
  }
}

/** 消息滚动区（两个布局分支共用，2026-09-20 抽取）：滚动容器 + 右下角
 *  「跳到最新」浮动按钮。对话一长，手翻到最新要很久（用户实测）；
 *  点击瞬时落底并立即恢复轮询跟随（P2-B 采样语义不变——跳底本就是「我要贴底」）。
 *  「跳到顶部」（2026-09-20 归档对齐批）：右上角镜像钮，距顶超阈值浮现，点击落 0
 *  （到顶 = 本次加载窗口的顶——更早内容靠「加载更早消息」分页）。
 *  wrapper 持 relative 定位、滚动容器在内层：浮动按钮若放进滚动容器内部
 *  会随内容滚走，放 wrapper 上才能常驻边角 */
function MessageScrollArea({
  ref: areaRef,
  fontScale,
  showJump,
  showJumpTop,
  onScroll,
  onJump,
  onJumpTop,
  children,
}: {
  /** 滚动容器 ref（React 19 ref-prop 通道；自建 areaRef prop 触发 react-hooks/refs） */
  ref?: Ref<HTMLDivElement>;
  fontScale: number;
  showJump: boolean;
  showJumpTop: boolean;
  onScroll: () => void;
  onJump: () => void;
  onJumpTop: () => void;
  children: ReactNode;
}) {
  return (
    <div className="conversation-history relative min-h-0 min-w-0 flex-1">
      <div
        ref={areaRef}
        data-testid="message-area"
        data-font-scale={fontScale}
        className="h-full overflow-y-auto px-3 pt-3"
        onScroll={onScroll}
      >
        {children}
      </div>
      {showJumpTop && (
        <button
          type="button"
          data-testid="jump-to-top"
          aria-label={i18n.t("mobile.detail.jumpTop")}
          title={i18n.t("mobile.detail.jumpTop")}
          onClick={onJumpTop}
          className="absolute top-3 right-3 z-10 rounded-full border border-[var(--cb)] bg-[var(--cbg)] p-2 text-[var(--mut)] shadow-md hover:bg-[var(--cbg)] dark:hover:bg-[var(--btnp)]"
        >
          <ArrowUpToLine size={16} />
        </button>
      )}
      {showJump && (
        <button
          type="button"
          data-testid="jump-to-bottom"
          aria-label={i18n.t("mobile.detail.jumpLatest")}
          title={i18n.t("mobile.detail.jumpLatest")}
          onClick={onJump}
          className="absolute right-3 bottom-3 z-10 rounded-full border border-[var(--cb)] bg-[var(--cbg)] p-2 text-[var(--mut)] shadow-md hover:bg-[var(--cbg)] dark:hover:bg-[var(--btnp)]"
        >
          <ArrowDownToLine size={16} />
        </button>
      )}
    </div>
  );
}

/** **计划待确认预期态**（丁T2，纯函数，镜像后端 `remote::api::plan_pending_tail_index`）：
 *  消息尾部存在计划类消息（`kind="plan"` / `"plan-file"`）且其后**无**用户消息、无工具
 *  事件 → 终端正在等这个计划的确认。
 *
 *  **为什么要在前端也判一份**（后端已判、字段为 `planPending`）：ApproveCard 的挂载门是
 *  刻意的红灯门（丁T1 裁决），而 codex 的计划提案**不落 Waiting**（`codex_parser` 的兜底红
 *  已废）——没有这一判据，卡根本不会挂载，后端就算把 `available=true` 算出来也没有消费方。
 *  前端这份的作用是**决定要不要去打那一发 GET**（挂载门），后端那份才是**权威判定**
 *  （`available` / `planPending` 载荷）；两者同源同判据，前端**只放宽门，不做可用性裁决**
 *  ——`available=false`（非码族工具 / 计划已消费 / 后端判定不同）时卡片照常自隐。
 *
 *  `tool` 收窄到计划对话框族（codex/kimi——镜像后端 `plan_dialog_family`）；**claude
 *  2026-10-04 起纳入**：其计划批准等待经状态层修复已落 Waiting（红灯门本就开），纳入
 *  纯为与后端判据同源（后端扫描器的 claude 计划预期态补位见 `remote::api` 同日注），
 *  并覆盖「终端对话框未绘制、载荷走 planPending 形态」时的挂载面。当年排除 claude 的
 *  依据「走既有 waiting 门（Waiting + detect）就够」已被实况证伪：detect 对原生 UI
 *  文案恒 miss（详见后端注释的取证链）。
 *
 *  **未覆盖面（丁T2 复审 N4，与后端判据同款，如实申报）**：三条清除信号（user /
 *  tool-call / tool-result）并非穷尽——codex 选「No, stay in Plan mode」后既不注入用户
 *  消息也不必然产工具事件，预期态可能长挂（提示条持续显示）。真机 203 条 rollout 未
 *  观察到该样本，标为待取证（详见后端 `plan_pending_tail_index` 文档的同名小节）。 */
export function isPlanPending(
  messages: SessionMessage[] | null,
  tool: string | null | undefined
): boolean {
  if (messages === null || messages.length === 0) return false;
  if (tool !== "codex" && tool !== "kimi" && tool !== "claude") return false;
  let last = -1;
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    const k = messages[i].kind;
    if (k === "plan" || k === "plan-file") {
      last = i;
      break;
    }
  }
  if (last < 0) return false;
  for (let i = last + 1; i < messages.length; i += 1) {
    const k = messages[i].kind;
    if (k === "user" || k === "tool-call" || k === "tool-result") return false;
  }
  return true;
}

// ============================================================
// 组件
// ============================================================

type CodexQuestionGroup = {
  key: string;
  members: CodexAsyncQuestionView[];
  live: CodexAsyncQuestionView[];
  allAnswered: boolean;
};

/** 按来源 turn/item 分组，供停靠区与已答锚清理共用（去重 + 题号排序）。 */
function groupCodexQuestions(questions: CodexAsyncQuestionView[]): CodexQuestionGroup[] {
  const unique = questions.filter(
    (question, index, all) =>
      all.findIndex((other) => other.questionKey === question.questionKey) === index
  );
  const grouped = new Map<string, CodexAsyncQuestionView[]>();
  for (const question of unique) {
    const key = `${question.sourceTurnId}|${question.sourceItemId}`;
    grouped.set(key, [...(grouped.get(key) ?? []), question]);
  }
  return [...grouped.entries()].map(([key, members]) => {
    const sorted = [...members].sort((a, b) => a.questionIndex - b.questionIndex);
    return {
      key,
      members: sorted,
      live: sorted.filter(
        (question) => question.state === "pending" || question.state === "temporarily_blocked"
      ),
      allAnswered: sorted.length > 0 && sorted.every((question) => question.state === "answered"),
    };
  });
}

// 只跨目标保留按完整身份分区的草稿；消息、滚动和文件树在新目标首帧即重建。
export default function SessionDetail(props: SessionDetailProps) {
  const { session, expectedHostId, workspaceKey: workspaceKeyProp } = props;
  const identity = JSON.stringify([
    expectedHostId,
    workspaceKeyProp,
    session.agentType,
    session.id,
    session.windowIdentity,
    session.dshInstanceId,
  ]);
  const [fallbackStore] = useState(createWorkspaceStore);
  const [localEdits, setLocalEdits] = useState<Record<string, ComposerDraftRequest[]>>({});
  const edits = props.editDrafts ?? localEdits;
  const setEdits = props.onEditDraftsChange ?? setLocalEdits;
  const localConsumedEditIdsRef = useRef<Record<string, Set<string>>>({});
  const [editScope, setEditScope] = useState<string>("");
  const editDraftKey = editScope ? `${identity}|${editScope}` : identity;
  const legacySessionKey = JSON.stringify([session.agentType, session.dshInstanceId, session.id]);
  const enqueueEditDraft = useCallback(
    (draft: ComposerDraftRequest) => {
      const targetKey = props.editDrafts !== undefined ? legacySessionKey : editDraftKey;
      const alreadyConsumed = props.isEditDraftConsumed
        ? props.isEditDraftConsumed(targetKey, draft.actionId)
        : localConsumedEditIdsRef.current[targetKey]?.has(draft.actionId) === true;
      if (alreadyConsumed) return;
      setEdits((current) => {
        const list = current[targetKey] ?? [];
        if (list.some((item) => item.actionId === draft.actionId)) return current;
        return { ...current, [targetKey]: [...list, draft] };
      });
    },
    [editDraftKey, legacySessionKey, props.editDrafts, props.isEditDraftConsumed, setEdits]
  );
  const consumeEditDraft = useCallback(
    (actionId: string) => {
      const targetKey = props.editDrafts !== undefined ? legacySessionKey : editDraftKey;
      if (props.onEditDraftConsumed) {
        props.onEditDraftConsumed(targetKey, actionId);
      } else {
        const set = (localConsumedEditIdsRef.current[targetKey] ??= new Set());
        set.add(actionId);
      }
      setEdits((current) => ({
        ...current,
        [targetKey]: (current[targetKey] ?? []).filter((draft) => draft.actionId !== actionId),
      }));
    },
    [editDraftKey, legacySessionKey, props.editDrafts, props.onEditDraftConsumed, setEdits]
  );
  const activeEditKey = props.editDrafts !== undefined ? legacySessionKey : editDraftKey;
  return (
    <SessionDetailContent
      {...props}
      key={identity}
      identity={identity}
      editDraftKey={activeEditKey}
      onEditScopeChange={setEditScope}
      fallbackStore={fallbackStore}
      editDraft={edits[activeEditKey]?.[0]}
      enqueueEditDraft={enqueueEditDraft}
      consumeEditDraft={consumeEditDraft}
    />
  );
}

function SessionDetailContent({
  identity,
  editDraftKey,
  onEditScopeChange,
  fallbackStore,
  composerDrafts: externalComposerDrafts,
  onComposerDraftsChange,
  editDraft,
  enqueueEditDraft,
  consumeEditDraft,
  session,
  onBack,
  windowDetached = false,
  windowReadEpoch = 0,
  onWindowIdentityChanged,
  workspaceKey: workspaceKeyProp,
  workspaceSendBinding,
  expectedHostId,
  workspace,
  onWorkspaceChange,
  onDraftChange,
  onClearSubmittedDraft,
  onAttachmentsChange,
  onClearSubmittedAttachments,
  onPendingSendChange,
  presentation,
  onWindowHeaderChange,
  onRequestDetail,
  onRequestConversation,
  onHideDetail,
  onConversationAttentionChange,
  processToggleSignal,
  onProcessControlChange,
  refreshSignal,
}: SessionDetailProps & {
  identity: string;
  editDraftKey: string;
  onEditScopeChange: (scope: string) => void;
  fallbackStore: ReturnType<typeof createWorkspaceStore>;
  editDraft?: ComposerDraftRequest;
  enqueueEditDraft: (draft: ComposerDraftRequest) => void;
  consumeEditDraft: (actionId: string) => void;
}) {
  // ===== T05：会话级工作区状态（不属于本展示宿主） =====
  // 生产路径：App 持唯一 store，按 `<origin>|<agentType>:<id>` 订阅后把快照与写回
  // 回调传入本组件——返回看板 / 切换 A→B→A 不丢草稿、阅读锚点、预览目标与筛选。
  // 独立渲染路径（既有测试 / 组件单测）：内建一个临时 store，仍按会话身份隔离，
  // 但不跨卸载存活（与旧行为一致的兜底；生产不依赖此分支）。
  // 传了 workspaceKey 但没传数据对（半套 props）时，内建 store 也沿用该 key 口径，
  // 避免出现「外部 key」与「local key」两套状态
  const fallbackWorkspaceKey = workspaceKeyProp ?? workspaceKey(expectedHostId ?? "local", session);
  const activeWorkspaceKey = fallbackWorkspaceKey;
  const fallbackSendBinding = useMemo(
    () => bindWorkspaceSend(fallbackStore, fallbackWorkspaceKey),
    [fallbackStore, fallbackWorkspaceKey]
  );
  const fallbackSnapshot = useSyncExternalStore(
    useCallback(
      (onChange: () => void) => fallbackStore.subscribe(fallbackWorkspaceKey, onChange),
      [fallbackStore, fallbackWorkspaceKey]
    ),
    useCallback(
      () => fallbackStore.get(fallbackWorkspaceKey),
      [fallbackStore, fallbackWorkspaceKey]
    )
  );
  // 成对守卫：快照 / 通用写回 / 草稿写入口 / 条件清稿必须同时提供；缺任一项都
  // 退回内建 store（只写一半绝不允许——草稿若绕开专用入口，版本门就失效）
  const externalWorkspace =
    workspace !== undefined &&
    onWorkspaceChange !== undefined &&
    onDraftChange !== undefined &&
    onClearSubmittedDraft !== undefined
      ? { workspace, onWorkspaceChange, onDraftChange, onClearSubmittedDraft }
      : null;
  /**
   * **C07 / I9 / T05：外部绑定的完整性与写入主权判定。**
   *
   * 必须区分三种情况，绝不把「外部绑定不完整」误判成「独立渲染」：
   * - **standalone**：外层**完全没有**提供任何工作区/发送 props（独立渲染路径，
   *   如组件单测）。此时用内建 store + 内建发送绑定，读写同一所有者。
   * - **external**：外层提供了完整的一套（草稿四件套 + 发送绑定 + 附件写入口 +
   *   未决写回）。读写都走**同一个**外部 store（`attachmentStoreIdentity` 与
   *   `sendBinding` 必须来自同一个 `workspaceSendBinding`）。
   * - **partial**：外层提供了**部分** props（例如只有草稿，或缺发送绑定/附件
   *   写入口/未决写回）。此时写入主权未证：附件与发送一律只读（可显示、禁上传/
   *   禁删/**禁发**），绝不退回无绑定直发去架空原槽；草稿仍可编辑（版本门由
   *   外层持有，属安全面）。
   *
   * 依据：无法按原批次清理的附件绝不能被发送；外部未决状态无法读写的入口不得
   * 自行发新动作。不是为测试放宽。
   */
  const anyExternalBindingProp =
    workspace !== undefined ||
    onWorkspaceChange !== undefined ||
    onDraftChange !== undefined ||
    onClearSubmittedDraft !== undefined ||
    workspaceSendBinding !== undefined ||
    onAttachmentsChange !== undefined ||
    onClearSubmittedAttachments !== undefined ||
    onPendingSendChange !== undefined;
  const externalSendOwnership =
    externalWorkspace !== null &&
    workspaceSendBinding !== undefined &&
    onAttachmentsChange !== undefined &&
    onClearSubmittedAttachments !== undefined;
  const externalAttachmentBatch = workspace?.attachments ?? [];
  /**
   * 三态（决定附件/未决发送的读、写与禁用）：
   * - external：完整外部绑定（读写同一所有者）；
   * - partial：外部绑定不完整 → 附件只读、禁发、未决只显示；
   * - standalone：无任何外部绑定 → 内建 store。
   */
  const attachmentBinding: "external" | "partial" | "standalone" = externalSendOwnership
    ? "external"
    : anyExternalBindingProp
      ? "partial"
      : "standalone";
  const workspaceState: WorkspaceState = externalWorkspace?.workspace ?? fallbackSnapshot;
  const fallbackUpdateWorkspace = useCallback(
    (patch: WorkspacePatch) => fallbackStore.update(fallbackWorkspaceKey, patch),
    [fallbackStore, fallbackWorkspaceKey]
  );
  const updateWorkspace = externalWorkspace?.onWorkspaceChange ?? fallbackUpdateWorkspace;
  // F04：草稿专用入口（外部 = App 按 key 绑定的 store 方法；独立渲染 = 内建 store）。
  // 函数式更新由 store 现读当前草稿求值，不再维护本组件的 draftRef。
  const fallbackChangeDraft = useCallback(
    (value: string | ((prev: string) => string)) =>
      fallbackStore.setDraft(fallbackWorkspaceKey, value),
    [fallbackStore, fallbackWorkspaceKey]
  );
  const fallbackClearSubmittedDraft = useCallback(
    (submittedVersion: number) =>
      fallbackStore.clearDraftIfVersion(fallbackWorkspaceKey, submittedVersion),
    [fallbackStore, fallbackWorkspaceKey]
  );
  const changeDraftText = externalWorkspace?.onDraftChange ?? fallbackChangeDraft;
  const clearSubmittedDraft =
    externalWorkspace?.onClearSubmittedDraft ?? fallbackClearSubmittedDraft;
  // C07：附件批次/未决发送身份与草稿同层：外部完整绑定优先，独立渲染退回内建
  // store（与草稿同一 workspaceKey，绝不跨会话串用）；只读态不提供写入口。
  const fallbackChangeAttachments = useCallback(
    (value: PendingAttachment[] | ((prev: PendingAttachment[]) => PendingAttachment[])) =>
      fallbackStore.setAttachments(fallbackWorkspaceKey, value),
    [fallbackStore, fallbackWorkspaceKey]
  );
  const fallbackClearSubmittedAttachments = useCallback(
    (ids: readonly string[]) => fallbackStore.clearSubmittedAttachments(fallbackWorkspaceKey, ids),
    [fallbackStore, fallbackWorkspaceKey]
  );
  const fallbackChangePendingSend = useCallback(
    (pending: WorkspacePendingSend | null) =>
      fallbackStore.setPendingSend(fallbackWorkspaceKey, pending),
    [fallbackStore, fallbackWorkspaceKey]
  );
  // 读、写、清理、发送绑定**全部由同一个 attachmentBinding 派生**——不允许
  // 各处各自 `?? fallback`（那会让显示读外部、写入落内建 store，I9 缺陷本体）。
  const attachmentsForComposer: PendingAttachment[] | undefined =
    attachmentBinding === "external" || attachmentBinding === "partial"
      ? externalAttachmentBatch
      : fallbackSnapshot.attachments;
  const changeAttachmentsForComposer =
    attachmentBinding === "external"
      ? onAttachmentsChange
      : attachmentBinding === "standalone"
        ? fallbackChangeAttachments
        : undefined;
  const clearSubmittedAttachmentsForComposer =
    attachmentBinding === "external"
      ? onClearSubmittedAttachments
      : attachmentBinding === "standalone"
        ? fallbackClearSubmittedAttachments
        : undefined;
  // **T05 / Blocker 2**：partial 也从**外部快照**读未决/终态（否则外部原动作
  // 在恢复面板里根本不显示，用户看不到待核对入口）。
  const pendingSendForComposer: WorkspacePendingSend | null =
    attachmentBinding === "external" || attachmentBinding === "partial"
      ? (workspace?.pendingSend ?? null)
      : fallbackSnapshot.pendingSend;
  const changePendingSendForComposer =
    attachmentBinding === "external"
      ? onPendingSendChange
      : attachmentBinding === "standalone"
        ? fallbackChangePendingSend
        : undefined;
  const sendOutcomeForComposer =
    attachmentBinding === "external"
      ? workspaceState.sendOutcome
      : attachmentBinding === "partial"
        ? (workspace?.sendOutcome ?? null)
        : fallbackSnapshot.sendOutcome;
  /** 发送绑定：只有完整外部绑定或独立渲染才有；partial 不挂 binding，
   *  并由 `attachmentsReadOnly` 统一禁发（绝不退回无绑定直发）。 */
  const sendBinding =
    attachmentBinding === "external"
      ? workspaceSendBinding
      : attachmentBinding === "standalone"
        ? fallbackSendBinding
        : undefined;
  /** 附件写目标（ZCode 面板的 store 身份）：必须与 `sendBinding` 同源。 */
  const attachmentStoreIdentity =
    attachmentBinding === "external"
      ? workspaceSendBinding
      : attachmentBinding === "standalone"
        ? fallbackSendBinding
        : undefined;
  /** partial（外部绑定不完整）与只读批次：附件区只读且禁发（见上方契约）。 */
  const attachmentsReadOnly = attachmentBinding === "partial";
  const legacyDraftKey = JSON.stringify([session.agentType, session.dshInstanceId, session.id]);
  const effectiveDraftText =
    attachmentBinding === "standalone" && externalComposerDrafts !== undefined
      ? (externalComposerDrafts[legacyDraftKey]?.text ?? "")
      : workspaceState.draft;
  const effectiveDraftVersion =
    attachmentBinding === "standalone" && externalComposerDrafts !== undefined
      ? (externalComposerDrafts[legacyDraftKey]?.revision ?? 0)
      : workspaceState.draftVersion;
  const effectiveChangeDraftText = useCallback(
    (value: string | ((prev: string) => string)) => {
      if (attachmentBinding === "standalone" && onComposerDraftsChange !== undefined) {
        onComposerDraftsChange((prev) => {
          const cur = prev[legacyDraftKey] ?? { text: "", revision: 0 };
          const nextText = typeof value === "function" ? value(cur.text) : value;
          return {
            ...prev,
            [legacyDraftKey]: { text: nextText, revision: cur.revision + 1 },
          };
        });
        return;
      }
      changeDraftText(value);
    },
    [attachmentBinding, changeDraftText, legacyDraftKey, onComposerDraftsChange]
  );
  const effectiveClearSubmittedDraft = useCallback(
    (submittedVersion: number) => {
      if (attachmentBinding === "standalone" && onComposerDraftsChange !== undefined) {
        onComposerDraftsChange((prev) => {
          const cur = prev[legacyDraftKey];
          if (!cur || cur.revision !== submittedVersion) return prev;
          return {
            ...prev,
            [legacyDraftKey]: { text: "", revision: cur.revision + 1 },
          };
        });
        return;
      }
      clearSubmittedDraft(submittedVersion);
    },
    [attachmentBinding, clearSubmittedDraft, legacyDraftKey, onComposerDraftsChange]
  );
  const updateWorkspaceRef = useRef(updateWorkspace);
  useEffect(() => {
    updateWorkspaceRef.current = updateWorkspace;
  }, [updateWorkspace]);
  /** 最近一次渲染读到的会话工作区快照（key 切换时重新取初值用） */
  const workspaceStateRef = useRef(workspaceState);
  useEffect(() => {
    workspaceStateRef.current = workspaceState;
  }, [workspaceState]);

  const appForm = session.agentType === "codex" && session.form === "app";
  const contentIdentity = JSON.stringify([
    session.agentType,
    session.dshInstanceId ?? null,
    session.id,
    appForm,
  ]);
  const [messagesState, setMessagesState] = useState<
    | (MessagePageRead & {
        messages: SessionMessage[];
        codexSavedSource?: "rollout" | "thread_history";
        truncated: boolean;
      })
    | null
  >(null);
  const committedMessages = messagesState?.identity === contentIdentity ? messagesState : null;
  const messages = committedMessages?.messages ?? null;
  const messageReadSerial = useRef(0);
  const activeMessageRead = useRef<MessagePageRead | null>(null);
  const [failedMessageRead, setFailedMessageRead] = useState<MessagePageRead | null>(null);
  const beginMessageRead = useCallback((identity: string, requestedLimit: number) => {
    const read = { identity, requestedLimit, serial: ++messageReadSerial.current };
    activeMessageRead.current = read;
    setFailedMessageRead(null);
    return read;
  }, []);
  const endMessageRead = useCallback((read: MessagePageRead, failed = false) => {
    if (activeMessageRead.current !== read) return;
    activeMessageRead.current = null;
    if (failed) setFailedMessageRead(read);
  }, []);
  const codexSavedSource =
    messagesState?.identity === contentIdentity ? messagesState.codexSavedSource : undefined;
  const truncated = messagesState?.identity === contentIdentity ? messagesState.truncated : false;
  /** **B2.4**：透传给 MessageComposer 的最近用户消息稳定切片（晚到对账输入）。
   *  只给 `seq` + `ts` + `content`（协议零新增）；**首屏未加载（messages=null）时
   *  返回 `undefined`**——composer 据此把提交快照标成 Unknown，绝不当空快照。
   *  不做尾部截断（有界由分页 limit 保证）；useMemo 保持引用稳定。 */
  const recentUserMessages = useMemo(
    () =>
      messages === null
        ? undefined
        : messages
            .filter((message) => message.role === "user")
            .map((message) => ({
              seq: message.seq,
              ts: message.ts,
              content: message.content,
            })),
    [messages]
  );
  // ===== Codex Desktop IPC 投影（A snapshot）=====
  // 仅 Codex 会话订阅（其余工具 enabled=false 零开销）。可用性按服务端数据渲染：
  // - controllable / send_only / read_only：投影**替换** Codex 会话实时内容源（不与
  //   本地读取简单混排——同一历史两份源各说各话是骗人），原生 pending 出卡（只读档
  //   卡面按 actionable=false 只读展示）、队列面板挂载；read_only = #172 解耦新增的
  //   只读档（读链已取证、写未开放）；
  // - compat_only / unavailable：不出投影正文与原生卡——保持旧 QuestionCard 路径，
  //   能力横幅仍按服务端档位诚实展示；
  // - state=null（无 IPC / 拉取中）：旧路径照旧，零回归。
  // stale：保留最后视图但禁写。
  // H12：**来源随形态**——只有 Desktop(App) 形态的 codex 会话才订阅投影；
  // CLI/TUI 同 thread 即使被 Desktop 认识，也必须走终端卡路径，不能取得投影。
  // **C04 / C-1**：打开会话时冻结的 hostId 随订阅下行——codex 三读端点（GET/SSE/
  // 分页）在建流/请求前核对宿主与工具身份，同地址换宿主后旧流不得继续读新主机。
  const codex = useCodexThread(
    session.id,
    session.agentType === "codex" && session.form === "app",
    expectedHostId !== undefined ? { expectedHostId, agentType: session.agentType } : undefined
  );
  // 投影对象由订阅产生，保留首次出现时的完整身份，避免切换瞬间复用旧附件。
  const [projectionOwner, setProjectionOwner] = useState({ identity, awaitingReset: false });
  let projectionIsCurrent = !projectionOwner.awaitingReset;
  if (projectionOwner.identity !== identity) {
    projectionIsCurrent = codex.state === null;
    setProjectionOwner({ identity, awaitingReset: !projectionIsCurrent });
  } else if (codex.state === null && projectionOwner.awaitingReset) {
    projectionIsCurrent = true;
    setProjectionOwner({ identity, awaitingReset: false });
  }
  const codexState =
    appForm && projectionIsCurrent && codex.stateSessionId === session.id ? codex.state : null;
  /** 附件图片资源控制器（Task 6）：整页共用一份，保证同会话消费者共享请求与
   *  object URL、全局最多两个在途；换会话时 hook 内部销毁旧 store。 */
  const artifactImages = useArtifactImages(session.id, session.agentType);
  // T05：页面共享停止控制器——**单例在本层持有**，composer 主按钮/紧凑入口与
  // 队列面板打断确认共用（stopping 互斥闸防多按钮各发一次破坏性打断；结果分诊、
  // 30 秒预算、Unknown 纪律都在 hook 内）。非 App 形态投影恒 null → 惰性控制器。
  const sessionPairingEpoch = useSyncExternalStore(
    subscribePairingEpoch,
    currentPairingEpoch,
    currentPairingEpoch
  );
  const [lastCodexSendInfo, setCurrentCodexSendInfo] = useState<{
    epoch: number;
    sessionId: string;
    info: SendInfo;
  } | null>(null);
  // A same-host re-pair can leave the old composer DTO in React state until the
  // next read returns. Never associate a new Stop ticket with that old device.
  const currentCodexSendInfo =
    lastCodexSendInfo?.epoch === sessionPairingEpoch && lastCodexSendInfo.sessionId === session.id
      ? lastCodexSendInfo.info
      : null;
  const [liveStopEscape, setLiveStopEscape] = useState<{
    sessionId: string;
    info: StopEscapeInfo;
  } | null>(null);
  const legacyStopEscape =
    (liveStopEscape?.sessionId === session.id ? liveStopEscape.info : undefined) ??
    currentCodexSendInfo?.stopEscape ??
    codexState?.stopEscape;
  const stopHost = expectedHostId ?? currentConfirmedHostId();
  const platform = currentHostPlatform(stopHost);
  const isOrdinaryNativeSession =
    appForm && currentCodexSendInfo?.codexWindowsText?.environment === "ordinary_native";
  // A missing platform on an ordinary session is not evidence for the legacy
  // macOS accessibility path. Until send-info is known, don't offer a legacy
  // Stop on an unclassified Windows app either.
  const windowsOrdinaryStop =
    isOrdinaryNativeSession && platform !== "macos" && platform !== "linux";
  const awaitingStopScope =
    appForm &&
    platform !== "macos" &&
    platform !== "linux" &&
    (currentCodexSendInfo === null ||
      (currentCodexSendInfo.route === "desktop_native_queue" &&
        !currentCodexSendInfo.codexWindowsText?.environment));
  const winStop = useWindowsCodexStop(
    windowsOrdinaryStop && !attachmentsReadOnly,
    session.id,
    currentCodexSendInfo?.hostId && currentCodexSendInfo.hostId !== stopHost ? undefined : stopHost,
    codexState && !codexState.stale ? codexState.activeTurnId : undefined,
    currentCodexSendInfo?.pairingScope
  );
  const observeCallerStop = winStop.observeCallerStop;
  const currentPairingScope = currentCodexSendInfo?.pairingScope;
  useLayoutEffect(() => {
    if (!windowsOrdinaryStop) return;
    return subscribeWindowsCallerStop((read) => {
      if (
        read.sessionId !== session.id ||
        read.hostId !== stopHost ||
        read.hostId !== currentConfirmedHostId() ||
        read.pairingEpoch !== currentPairingEpoch() ||
        (read.pairingScope && read.pairingScope !== currentPairingScope)
      )
        return;
      const attempt =
        isStopAttempt(read.attempt) &&
        read.attempt.hostId === stopHost &&
        read.attempt.sessionId === session.id
          ? read.attempt
          : undefined;
      observeCallerStop(read.order, read.info, attempt);
    });
  }, [windowsOrdinaryStop, session.id, stopHost, observeCallerStop, currentPairingScope]);
  const effectiveStopEscape = windowsOrdinaryStop
    ? winStop.info
    : awaitingStopScope
      ? undefined
      : legacyStopEscape;
  const legacyTurnControl = useCodexTurnControl(
    codexState,
    session.id,
    codex.refresh,
    effectiveStopEscape
  );
  // Ordinary Stop is independent of ordinary Send. Both page entry points open
  // the *same* frozen dialog; none has a direct legacy interrupt fallback.
  const codexTurnControl: CodexTurnControl =
    windowsOrdinaryStop || awaitingStopScope
      ? {
          ...legacyTurnControl,
          canStop: windowsOrdinaryStop && winStop.canStop,
          turnRunning:
            winStop.canStop ||
            winStop.stopping ||
            currentCodexSendInfo?.codexWindowsText?.presentation === "native_queue_busy_local",
          stopping: winStop.stopping,
          result: null,
          activeTurnId: winStop.info?.target?.turnId ?? null,
          openStopConfirmation: winStop.openStopConfirmation,
          stop: async () => null,
          canContinue: false,
          continuing: false,
          continueTurn: async () => null,
        }
      : legacyTurnControl;
  /** 每条消息的附件上下文（同回合提示词 / 每回合 12 图预算）：以 canonical 合并顺序
   *  的 loadedMessages 为准，翻页合并后仍只按真实回合取提示词，不借上一回合。 */
  const artifactContexts = useMemo(
    () => buildArtifactMessageContexts(codexState === null ? [] : codex.loadedMessages),
    [codexState, codex.loadedMessages]
  );
  /** 队列刷新独立信号（2026-10-20 复审 P2）：不依赖 Desktop 必须产生新帧——
   *  投影 revision 变化与发送回执各推进一次；旧会话的回调随组件卸载丢弃。 */
  const [queueTick, setQueueTick] = useState(0);
  /** 底部只展开一组；其余有效组收成一行切换（卡片仍挂载保草稿）。 */
  const [activeGroupKey, setActiveGroupKey] = useState<string | null>(null);
  // T04（spec §3.2）：其余有效组收进唯一「另有 N 组」入口的展开态（切换组后自动收起）。
  const [otherGroupsOpen, setOtherGroupsOpen] = useState(false);
  // T4（B6-04）：即时卡「跳过（仅 Tuvis）」的本地收起态——按
  // sessionId/requestKey/contextToken 归属，sessionStorage 只写收起标记
  // （无题号/草稿；与异步 group-archived、答题 action 锚前缀不同）。页面状态
  // 与 storage 同步更新；刷新后同代请求读标记保持收起，展开为首题空稿。
  const [pendingCollapsed, setPendingCollapsed] = useState<Record<string, boolean>>({});
  const pendingCollapseKey = useCallback(
    (requestKey: string, contextToken: string) =>
      `codex:pending-collapsed:${session.id}:${requestKey}:${contextToken}`,
    [session.id]
  );
  const pendingSkip = useCallback(
    (requestKey: string, contextToken: string) => {
      const marker = pendingCollapseKey(requestKey, contextToken);
      window.sessionStorage.setItem(marker, "1");
      justCollapsedMarker.current = marker;
      setPendingCollapsed((prev) => ({ ...prev, [marker]: true }));
    },
    [pendingCollapseKey]
  );
  const pendingRestore = useCallback(
    (requestKey: string, contextToken: string) => {
      const marker = pendingCollapseKey(requestKey, contextToken);
      window.sessionStorage.removeItem(marker);
      setPendingCollapsed((prev) => {
        const next = { ...prev };
        delete next[marker];
        return next;
      });
    },
    [pendingCollapseKey]
  );
  const pendingIsCollapsed = useCallback(
    (requestKey: string, contextToken: string) => {
      const marker = pendingCollapseKey(requestKey, contextToken);
      return pendingCollapsed[marker] === true || window.sessionStorage.getItem(marker) === "1";
    },
    [pendingCollapsed, pendingCollapseKey]
  );
  /** T4-A：最近一次展开的标记键（渲染后把焦点交回该卡容器）。 */
  const justExpandedMarker = useRef<string | null>(null);
  /** T4-A：最近一次收起的标记键（渲染后把焦点交给可见的展开入口）。 */
  const justCollapsedMarker = useRef<string | null>(null);
  // F08：适配详情/开关（移动端页内 sheet；只读展示 + 与桌面同源开关）。
  const [codexAdaptOpen, setCodexAdaptOpen] = useState(false);
  // R16：首次进入 App 会话的**轻提示**（一次；不要求用户先打开详情）。
  const [adaptHintVisible, setAdaptHintVisible] = useState(false);
  // S5：发送静态门「可尝试」结论（唯一来源 = MessageComposer 拉取的 send-info——
  // send_gate_static 的展示面单点；本组件不另发请求不另判）。能力横幅据此在
  // 可尝试时不再宣称「暂不能远程发送」（设计 §3.4）。换会话由 composer 重报。
  const [codexSendGate, setCodexSendGate] = useState<boolean | undefined>(undefined);
  /** 任务 9：交互路由（唯一来源 = MessageComposer 读到的 send-info 可选字段）。
   *  原生路由下**不挂**旧终端写控件（QuestionCard / ApproveCard / ModeBar）——
   *  这些控件的写动作在服务端已被 409 挡下，挂在界面上只会制造「点了没反应」的
   *  假象；未接入的能力由 OpenCodeNativePanel 如实说明。null = 旧流程（零变化）。 */
  const [routeObservation, setRouteObservation] = useState<{
    sessionId: string;
    route: "opencode_native" | "legacy" | null;
  } | null>(null);
  const routeDecided = routeObservation?.sessionId === session.id;
  const interactionRoute = routeDecided ? routeObservation.route : null;
  const [conversationTarget, setConversationTarget] = useState<HTMLDivElement | null>(null);
  const [showNativeHistory, setShowNativeHistory] = useState<boolean | null>(null);
  const [nativeSnapshot, setNativeSnapshot] = useState<PublicNativeView | null>(null);
  // 原生和旧历史的 seq 属于不同投影，不共用折叠覆盖。
  const [nativeFold, setNativeFold] = useState<{
    sessionId: string;
    bindingToken: string;
    collapsed: boolean;
    overrides: Map<string, boolean>;
  } | null>(null);
  const previousNativeSnapshot = useRef<PublicNativeView | null>(null);
  const nativeRoute = interactionRoute === "opencode_native";
  const currentNative = nativeSnapshot?.sessionId === session.id ? nativeSnapshot : null;
  const windowScoped = session.windowIdentity !== undefined;
  // 详情页拿到 `/view` 后，顶栏优先使用原生目录/运行态；标题仍来自后端按完整
  // 窗键维护的原生展示缓存（`session.title`，不读默认库字段）。只对 Windows
  // 窗口卡生效：非窗口会话的状态还包含 hook/审批等权威信号，不能被消息投影的
  // runtimeState 覆盖（避免把等待审批的红态误降为运行/空闲）。
  const nativeHeaderDirectory = windowScoped ? currentNative?.directory?.trim() || null : null;
  const nativeHeaderProjectName = (() => {
    if (!nativeHeaderDirectory) return null;
    const trimmed = nativeHeaderDirectory.replace(/[\\/]+$/, "");
    const cut = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
    return (cut >= 0 ? trimmed.slice(cut + 1) : trimmed) || null;
  })();
  const nativeHeaderRuntime = windowScoped ? currentNative?.runtimeState : undefined;
  const headerProjectName = nativeHeaderProjectName || session.projectName;
  const headerTitle = displaySessionTitle(session, i18n.t);
  const headerStatus =
    nativeHeaderRuntime === "running"
      ? ("processing" as const)
      : nativeHeaderRuntime === "idle" || nativeHeaderRuntime?.startsWith("idle:")
        ? ("idle" as const)
        : session.status;
  // 「回合状态是否已知」由服务端显式字段决定（unknown/缺席 = 未知），不看活动
  // 时间；`/view` 的 runtimeState 在场时优先。标题/更新时间与状态未知互不连带。
  const sessionRuntimeStateKnown = (session as Session & { runtimeStateKnown?: boolean })
    .runtimeStateKnown;
  const windowStatusUnknown =
    windowScoped &&
    (nativeHeaderRuntime !== undefined
      ? nativeHeaderRuntime.trim() === "" || nativeHeaderRuntime === "unknown"
      : sessionRuntimeStateKnown !== undefined
        ? !sessionRuntimeStateKnown
        : session.lastActivityAt === "");
  // 只向当前工作区上报逐窗展示信息，不用原生投影改写看板真值。
  useEffect(() => {
    if (!windowScoped || !workspaceKeyProp || !onWindowHeaderChange) return;
    onWindowHeaderChange({
      key: workspaceKeyProp,
      project: headerProjectName,
      unknown: windowStatusUnknown,
      status: headerStatus,
    });
    return () => onWindowHeaderChange(null);
  }, [
    windowScoped,
    workspaceKeyProp,
    onWindowHeaderChange,
    headerProjectName,
    windowStatusUnknown,
    headerStatus,
  ]);
  const nativeConversation =
    windowScoped ||
    (nativeRoute &&
      showNativeHistory !== true &&
      (showNativeHistory === false || currentNative?.complete === true));
  /** 该会话是否可能走原生路由（与 MessageComposer 同一判据：只有 OpenCode 被原生接口服务）。 */
  const couldBeNative = session.agentType === "opencode";
  const handleInteractionRoute = useCallback(
    (route: "opencode_native" | "legacy" | null) => {
      setRouteObservation({ sessionId: session.id, route });
    },
    [session.id]
  );
  const routeSessionRef = useRef(session.id);
  useEffect(() => {
    if (routeSessionRef.current === session.id) return;
    routeSessionRef.current = session.id;
    // 换会话即失效（等新 composer 的 send-info 重报；null = 不猜）
    setCodexSendGate(undefined);
    setShowNativeHistory(null);
  }, [session.id]);
  // F8/R6：send-info 外部刷新信号——三类**后端真实状态变化**都推进此 tick，
  // composer 据此事件驱动重拉（不做时刻轮询、不引 Tauri channel）：
  // ① 同页打断受理/恢复队列（CodexQueuePanel 的 onQueueStateChanged）；
  // ② 能力档位翻转（设置页关闭/重开自动适配——R6 后端 republish 生产帧，
  //    availability 随 caps 活门翻转，SSE 下游真收到）；
  // ③ 投影帧到达（跨设备起源）。R-T4 起投影帧自带 queuePaused，且暂停变化点
  //    （打断前置落行/撤回/resume/settle）各自 republish——**只翻 queuePaused** 的
  //    帧（revision 不动，Desktop 零新帧）正是 B 打断 RPC 超时 UnknownDelivery 时
  //    A 能看到暂停的唯一通道；send-info 仍是暂停门的唯一权威读取口。③ 走去抖
  //    合并（流式输出每 ~100ms 推进 revision，若每次都重拉会打爆 send-info；自
  //    首个未处理触发起超过上限即立即重拉——与 CodexQueuePanel 的 refreshSignal
  //    同款节奏）。
  const [sendInfoTick, setSendInfoTick] = useState(0);
  // 草稿正文和待回填队列归详情页持有，布局切换重挂 composer 不丢稿、不重放。
  // T05 起**草稿正文归会话工作区**（workspaceState.draft）：返回看板 / 切 A→B→A
  // 由 App 持有的 store 恢复；这里不再维护 per-session 的本地 map。
  const [composerHasDraft, setComposerHasDraft] = useState(false);
  // 草稿即时值由 store 的函数式 setDraft 承担（现读当前值求值）——本组件不再
  // 维护 draftRef；写草稿一律走 changeDraftText（F04 版本前移的唯一入口）。
  const bumpSendInfo = useCallback(() => setSendInfoTick((t) => t + 1), []);
  // R02：消息进入 codex 队列后也必须重拉 send-info——空暂停在发送前自隐，
  // 但新消息留队后暂停会冻结接力，必须立即显示“队列已暂停，恢复后发送”。
  const bumpQueue = useCallback(() => {
    setQueueTick((t) => t + 1);
    bumpSendInfo();
  }, [bumpSendInfo]);
  // Polling short-lived Windows Stop tickets must not churn the text ticket
  // or pending edits. Only refresh the existing queue on actual queue facts
  // or an attempt transition (the native route has no dependable SSE here).
  const windowsQueueFacts =
    windowsOrdinaryStop && winStop.queueFactsKey
      ? JSON.stringify([
          winStop.queueFactsKey,
          winStop.attempt?.attemptId,
          winStop.attempt?.revision,
          winStop.result,
        ])
      : null;
  useEffect(() => {
    if (windowsQueueFacts !== null) bumpQueue();
  }, [windowsQueueFacts, bumpQueue]);
  // T05 刷新通知：停止落地（任何结果——含不确定）→ 队列与 send-info 各刷新一次
  // （回合终态、屏障释放、打断后的持久暂停都可能已变化；与队列面板 F8 同一链路）
  useEffect(() => {
    if (codexTurnControl.result === null) return;
    bumpQueue();
  }, [codexTurnControl.result, bumpQueue]);
  const codexAvailability = codexState?.availability ?? null;
  const codexRuntime = codexState?.runtimeStatus ?? null;
  const codexPendingCount = codexState?.pending.length ?? -1;
  const codexRevisionNow = codexState?.revision ?? null;
  const codexStale = codexState?.stale === true;
  // R-T4：队列暂停事实（旧载荷缺省 undefined → 与 false 同签——只有真实翻转才触发）
  const codexQueuePaused = codexState?.queuePaused === true;
  const prevFrameSigRef = useRef<string | null>(null);
  const sendInfoDebounceRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const sendInfoFirstPendingAtRef = useRef<number | null>(null);
  useEffect(() => {
    // 帧签名：档位 / 运行态 / pending 数 / revision / stale / 队列暂停任一变化 = 一帧事件。
    // 首拍（null → 首帧）不触发——composer 挂载时本来就会拉一次。
    // Gate F 修正：挂载渲染（codexState=null）**不是帧**——不写哨兵。此前哨兵在
    // 挂载即被写成 null 态签名字符串，导致首帧（snapshot）被误判为变化：去抖
    // 250ms 后必然多拉一次 send-info（浪费请求；对照测试里会拉到过渡期响应）。
    // availability=null ⇔ codexState=null（投影未达），据此判定「非帧」。
    const sig =
      codexAvailability === null
        ? null
        : `${codexAvailability}|${codexRuntime}|${codexPendingCount}|${codexRevisionNow}|${codexStale ? "stale" : "fresh"}|${codexQueuePaused ? "paused" : "resumed"}`;
    if (sig === null) return;
    const prev = prevFrameSigRef.current;
    prevFrameSigRef.current = sig;
    // 首帧（prev=null = 哨兵未置）只记录不触发——composer 挂载时本来就拉一次；
    // 此后只有签名真变化（availability/runtimeStatus/pending 数/revision/stale/queuePaused）
    // 才触发。
    if (prev === null || prev === sig) return;
    // 去抖 + 上限等待（CodexQueuePanel 同款：合并流式帧、不被流式饿死）
    if (sendInfoDebounceRef.current !== null) clearTimeout(sendInfoDebounceRef.current);
    const now = Date.now();
    if (sendInfoFirstPendingAtRef.current === null) sendInfoFirstPendingAtRef.current = now;
    const elapsed = now - sendInfoFirstPendingAtRef.current;
    const delay = Math.max(0, Math.min(250, 2000 - elapsed));
    sendInfoDebounceRef.current = setTimeout(() => {
      sendInfoDebounceRef.current = null;
      sendInfoFirstPendingAtRef.current = null;
      bumpSendInfo();
    }, delay);
  }, [
    codexAvailability,
    codexRuntime,
    codexPendingCount,
    codexRevisionNow,
    codexStale,
    codexQueuePaused,
    bumpSendInfo,
  ]);
  useEffect(
    () => () => {
      if (sendInfoDebounceRef.current !== null) {
        clearTimeout(sendInfoDebounceRef.current);
        sendInfoDebounceRef.current = null;
      }
    },
    []
  );
  // ordinary_native 无 IPC SSE 帧推送：以低开销 2.5s 只读轮询对齐桌面端三态变化
  // （切前台窗口 / 桌面端手动停止 / 暂停恢复）；首帧不立即同步请求以免干扰单测。
  const lastStopEscapeSigRef = useRef<string | null>(null);
  useEffect(() => {
    lastStopEscapeSigRef.current = null;
  }, [session.id]);
  useEffect(() => {
    if (!isOrdinaryNativeSession || windowsOrdinaryStop) return;
    let alive = true;
    const sid = session.id;
    const timer = setInterval(() => {
      if (typeof document !== "undefined" && document.visibilityState === "hidden") return;
      void fetchCodexStopEscape(sid).then((snap) => {
        if (!alive || snap === null) return;
        const info = snap.stopEscape;
        const sig = `${info.available}|${info.channel}|${info.continueAvailable === true}|${info.continueChannel ?? ""}|${info.reasonCode ?? ""}|${info.composerState ?? ""}|${snap.barrierBlocked ?? ""}|${snap.queuePaused ?? ""}|${snap.localQueuedCount ?? ""}`;
        if (lastStopEscapeSigRef.current === sig) return;
        lastStopEscapeSigRef.current = sig;
        setLiveStopEscape({ sessionId: sid, info });
        bumpQueue();
      });
    }, 2500);
    return () => {
      alive = false;
      clearInterval(timer);
    };
  }, [isOrdinaryNativeSession, windowsOrdinaryStop, session.id, bumpQueue]);
  // R16：**稳定来源路由**——Codex App 会话只走投影+新控件，断链也不回旧 TUI 卡；
  // CLI 会话保持旧的终端卡路径。
  useEffect(() => {
    if (!appForm) return;
    let alive = true;
    void (async () => {
      try {
        const details = await fetchCodexAdaptStatus(session.id);
        if (alive) setAdaptHintVisible(!details.hintSeen);
      } catch {
        // 读不到详情不打扰用户（提示只是辅助）。
      }
    })();
    return () => {
      alive = false;
    };
  }, [appForm, session.id]);
  const dismissAdaptHint = useCallback(() => {
    setAdaptHintVisible(false);
    void updateCodexAdaptSettings({ sessionId: session.id, action: "dismiss_hint" }).catch(
      () => undefined
    );
  }, [session.id]);
  const codexReady = codexState !== null;
  const codexRevision = codexState?.revision ?? null;
  useEffect(() => {
    if (codexReady) bumpQueue();
  }, [codexRevision, codexReady, bumpQueue]);
  // ===== 题卡跳过分层事实（useCodexThread 的 FactLedger 快照；SessionDetail 只派生）=====
  // descriptor（每 source 唯一 canonical gid）、unified（display/history/已受理回执
  // 按 (rev, 同钟 seq) 同 gid 择新）、observation（gid↔题体，exclude token/runtime）
  // 全部由 buildQuestionSkipFactsSnapshot 合成。**受理回执经会话订阅即时并入**——
  // GET 刷新失败不掩盖已知成功。
  const qsFacts = codexState?.questionSkipFacts;
  const [receiptTick, setReceiptTick] = useState(0);
  useEffect(() => {
    return subscribeAcceptedQuestionSkipReceipts(session.id, () =>
      setReceiptTick((tick) => tick + 1)
    );
  }, [session.id]);
  const qs = useMemo(() => {
    if (qsFacts === undefined) return null;
    // 帧事实 + 本会话已受理回执（同钟择新）合成分层快照。
    return buildQuestionSkipFactsSnapshot(qsFacts, getAcceptedQuestionSkipReceipts(session.id));
    // receiptTick 是订阅驱动的重算信号（回执落账先于通知，见 questionSkipOperations）。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [qsFacts, session.id, receiptTick]);
  const qsDerived = useMemo(() => {
    if (qs === null) return null;
    const unifiedByGid = new Map<string, QuestionSkipUnifiedFact>();
    for (const entry of qs.unifiedByGid) unifiedByGid.set(entry.gid, entry.fact);
    const displayByGid = new Map<string, QuestionDisplayGroupView>();
    for (const entry of qs.displayByGid) displayByGid.set(entry.gid, entry.view);
    const descriptorBySource = new Map<string, { gid: string; view: QuestionDisplayGroupView }>();
    for (const descriptor of qs.descriptorBySource) {
      descriptorBySource.set(`${descriptor.sourceTurnId}|${descriptor.sourceItemId}`, {
        gid: descriptor.gid,
        view: descriptor.view,
      });
    }
    const observations = new Map<string, QuestionSkipBodyObservation[]>();
    for (const observation of qs.observations)
      observations.set(observation.gid, observation.bodies);
    const bodyOf = (members: CodexAsyncQuestionView[]) =>
      [...members]
        .sort((a, b) => a.questionIndex - b.questionIndex)
        .map((question) => ({
          questionKey: question.questionKey,
          questionIndex: question.questionIndex,
          title: question.title,
          orderedOptions: [...question.options],
        }));
    const sameBodies = (
      a: QuestionSkipBodyObservation[],
      b: QuestionSkipBodyObservation[]
    ): boolean =>
      a.length === b.length &&
      a.every(
        (item, index) =>
          item.questionKey === b[index].questionKey &&
          item.questionIndex === b[index].questionIndex &&
          item.title === b[index].title &&
          item.orderedOptions.length === b[index].orderedOptions.length &&
          item.orderedOptions.every(
            (option, optionIndex) => option === b[index].orderedOptions[optionIndex]
          )
      );
    /** 题体一致性（descriptor gid 观察 vs 当前成员）：dock 隐藏、skip 入口、verified
     *  草稿认领**共用同一道闸**。**缺观察 ≠ 自动准入**——descriptor 与成员的 current
     *  关联必须被合法帧证实过；无观察或矛盾一律不准入（真 body 矛盾解除旧 hide 并
     *  禁新 skip/verified seed；lastKnown 只用于旧稿匹配，不认领新 body）。 */
    const bodyConsistent = (gid: string, members: CodexAsyncQuestionView[]): boolean => {
      const observed = observations.get(gid);
      if (observed === undefined) return false;
      if (members.length === 0) return false;
      return sameBodies(observed, bodyOf(members));
    };
    return {
      displayInvalid: qs.displayInvalid,
      historyInvalid: qs.historyInvalid,
      bodyConsistent,
      /** dock 隐藏：唯一 canonical descriptor gid 的统一决策为 skipped 且题体一致。 */
      dockHidden(sourceKey: string, members: CodexAsyncQuestionView[]): boolean {
        const descriptor = descriptorBySource.get(sourceKey);
        if (descriptor === undefined) return false;
        const unifiedFact = unifiedByGid.get(descriptor.gid);
        if (unifiedFact === undefined || unifiedFact.decision !== "skipped") return false;
        return bodyConsistent(descriptor.gid, members);
      },
      /** skip 入口资格事实：**统一决策事实**（merged view 传 Controls，避免旧
       *  display skipped 压掉新 history active）+ descriptor display 事实的完整性
       *  字段 + 题体一致性 + display 账未失效。gateFact = 帧事实（display 账原值，
       *  不含本端回执回声）——Done 释放只认 canonical 帧，回执回声不得解除恢复反馈。 */
      startFactFor(
        sourceKey: string,
        members: CodexAsyncQuestionView[]
      ): {
        view: GroupDisplayView;
        gateFact: { decision: QuestionDisplayDecision; revision: number };
        sourceComplete: boolean;
        sourceQuestionCount: number;
      } | null {
        const descriptor = descriptorBySource.get(sourceKey);
        if (descriptor === undefined) return null;
        const fact = displayByGid.get(descriptor.gid);
        const unifiedFact = unifiedByGid.get(descriptor.gid);
        if (fact === undefined || unifiedFact === undefined) return null;
        if (!bodyConsistent(descriptor.gid, members)) return null;
        return {
          view: {
            group: unifiedFact.group,
            revision: unifiedFact.revision,
            decision: unifiedFact.decision,
            latestNativeEffect: unifiedFact.latestNativeEffect,
            reasonCode: unifiedFact.reasonCode,
          },
          gateFact: { decision: fact.decision, revision: fact.revision },
          sourceComplete: fact.sourceComplete,
          sourceQuestionCount: fact.sourceQuestionCount,
        };
      },
      descriptorGidOf(sourceKey: string): string | null {
        return descriptorBySource.get(sourceKey)?.gid ?? null;
      },
      unifiedFactOf(gid: string): QuestionSkipUnifiedFact | null {
        return unifiedByGid.get(gid) ?? null;
      },
      observedTitleOf(gid: string): string | null {
        const observed = observations.get(gid);
        return observed !== undefined && observed.length === 1 ? observed[0].title : null;
      },
    };
  }, [qs]);
  /** 结果/恢复条目：每 gid 一条 = 服务端 history ∪ **真实已受理 skip 回执**（receipt
   *  仅在无 history 条目时补位——不拿 display 伪造 history；后续 server history 到达
   *  即按 gid 去重、按 (revision, 同钟 seq) 收敛进同一 unified 决策）。view 用合并
   *  后的统一事实；restore 回执不另立条目（其 active 世界由 dock start/入口资格表
   *  达，恢复说明走只读记录）。skipped → 恢复入口 + 原生效果；active → 只读记录。 */
  const skipHistoryEntries = useMemo(() => {
    if (qsDerived === null || qsFacts === undefined) {
      return [] as {
        gid: string;
        view: GroupDisplayView;
        gateFact: { decision: QuestionDisplayDecision; revision: number } | null;
        title: string | null;
        label: string;
      }[];
    }
    // restore 回执同样立条目（readOnly 记录自然呈现「已恢复」说明，直到 canonical
    // history 接管后按 gid 去重/事实择新）——不虚构 Native 成功，恢复只恢复展示。
    const acceptedReceipts = getAcceptedQuestionSkipReceipts(session.id);
    const displayFrameByGid = new Map(qsFacts.displayByGid.map((entry) => [entry.gid, entry]));
    const historyFrameByGid = new Map(qsFacts.historyByGid.map((entry) => [entry.gid, entry]));
    const receiptByGid = new Map(
      acceptedReceipts.map((receipt) => [groupIdentityKey(receipt.group), receipt] as const)
    );
    const gids: string[] = [];
    const seen = new Set<string>();
    for (const entry of qsFacts.historyByGid) {
      if (!seen.has(entry.gid)) {
        seen.add(entry.gid);
        gids.push(entry.gid);
      }
    }
    for (const gid of receiptByGid.keys()) {
      if (!seen.has(gid)) {
        seen.add(gid);
        gids.push(gid);
      }
    }
    const entries: {
      gid: string;
      view: GroupDisplayView;
      gateFact: { decision: QuestionDisplayDecision; revision: number } | null;
      title: string | null;
      label: string;
    }[] = [];
    for (const gid of gids) {
      const historyView = historyFrameByGid.get(gid)?.view ?? null;
      const unifiedFact = qsDerived.unifiedFactOf(gid);
      const group =
        unifiedFact?.group ?? historyView?.group ?? receiptByGid.get(gid)?.group ?? null;
      if (group === null || unifiedFact === null) continue; // 无统一事实不立条目（不猜）
      // 历史条目的准入事实**只取服务端帧事实**（display 账 / history 账），对应账
      // invalid 时不取该账；两账都在时按 (revision, 同钟 seq) 择新——history 已到
      // rev2、display 停在 rev1 时必须用 rev2 释放 Done，不能无条件 display 优先。
      // 两者都缺（receipt 补位条目/帧未到）→ 显式 null：不拿 unified view（可能是
      // 本端回执回声）冒充 canonical，否则回执会把 Done 提前释放回 Ready。
      // readOnly 条目本就不发布 gate；skipped 恢复条目用真实帧 expectedRevision，
      // 缺失时控制器按不可准入处理。
      const displayFrame = qsFacts.displayInvalid ? undefined : displayFrameByGid.get(gid);
      const historyFrame = qsFacts.historyInvalid ? undefined : historyFrameByGid.get(gid);
      const newerFrame =
        displayFrame === undefined
          ? historyFrame
          : historyFrame === undefined
            ? displayFrame
            : historyFrame.view.revision > displayFrame.view.revision ||
                (historyFrame.view.revision === displayFrame.view.revision &&
                  historyFrame.seq > displayFrame.seq)
              ? historyFrame
              : displayFrame;
      const gateFact =
        newerFrame === undefined
          ? null
          : { decision: newerFrame.view.decision, revision: newerFrame.view.revision };
      let title: string | null = historyView?.question?.title ?? null;
      if (title === null) {
        const descriptorGid = qsDerived.descriptorGidOf(
          `${unifiedFact.group.sourceTurnId}|${unifiedFact.group.sourceItemId}`
        );
        if (descriptorGid === gid) title = qsDerived.observedTitleOf(gid);
      }
      entries.push({
        gid,
        view: {
          group: unifiedFact.group,
          revision: unifiedFact.revision,
          decision: unifiedFact.decision,
          latestNativeEffect: unifiedFact.latestNativeEffect,
          reasonCode: unifiedFact.reasonCode,
        },
        gateFact,
        title,
        label:
          title ??
          `${unifiedFact.group.sourceTurnId} · ${unifiedFact.group.sourceItemId} · ${unifiedFact.group.contentGeneration}`,
      });
    }
    return entries;
  }, [qsDerived, qsFacts, session.id]);
  /** 跳过/恢复后的专用刷新：走真投影 refresh（GET + SSE 自会推进），不混
   *  answer/queue 的 queueTick 语义。 */
  const refreshCodex = codex.refresh;
  const onSkipChanged = useCallback(() => {
    void refreshCodex();
  }, [refreshCodex]);
  // 有效卡：当前可答组，或本机已发出过动作（sessionStorage 锚）的待核对组。
  // 历史已答/无锚 unknown 一律不渲染（2026-10-28 用户裁决）。
  //
  // 2026-11-04 补：手动收纳（archived）。桌面端答完后 Tuvis 若读不出「已答」
  // （契约失配/事件漏帧），卡会永久滞留且无出口——用户可显式声明"已在桌面处理"，
  // 该组在**本机**隐藏，不再占位。收纳只作用于本机展示，不向桌面发送任何动作
  // （`onArchive` 契约）；桌面若确有新回合，题目换代后 sourceTurnId/sourceItemId
  // 变化即生成新 storage key，卡自然重新出现——不会被一次收纳永久吞掉。
  const inbox = useMemo(() => {
    const pending = (codexState?.pending ?? []).filter(
      (item, index, all) => all.findIndex((other) => other.requestKey === item.requestKey) === index
    );
    const groups = groupCodexQuestions(codexState?.asyncQuestions ?? []).map((group) => ({
      ...group,
      hasAnchor: Boolean(
        window.sessionStorage.getItem(
          `codex:group:${session.id}:${group.members[0]?.sourceTurnId}:${group.members[0]?.sourceItemId}`
        )
      ),
      isArchived: Boolean(
        window.sessionStorage.getItem(
          `codex:group-archived:${session.id}:${group.members[0]?.sourceTurnId}:${group.members[0]?.sourceItemId}`
        )
      ),
    }));
    const retainedGroups = groups.filter(
      (group) => group.live.length > 0 || (group.hasAnchor && !group.allAnswered)
    );
    // 跳过事实（descriptor gid 统一决策 skipped 且题体一致）：整组退出 dock/count/
    // activeGroup，只留历史恢复入口（恢复后事实翻回 active 即自动回归）。
    const panelGroups = retainedGroups.filter(
      (group) => !(qsDerived !== null && qsDerived.dockHidden(group.key, group.members))
    );
    const visibleGroups = panelGroups.filter((group) => !group.isArchived);
    const archivedGroups = panelGroups.filter((group) => group.isArchived);
    return {
      pending,
      groups: visibleGroups,
      retainedGroups,
      panelGroups,
      archivedGroups,
      count: pending.length + visibleGroups.length,
    };
  }, [codexState, session.id, queueTick, qsDerived]);

  const inboxPendingForCleanup = inbox.pending;
  // T4-C：**新鲜**投影确认退场/换代后清理旧收起标记；仅清本会话前缀。同
  // requestKey 换新 contextToken 时，旧 token 的标记键不再命中 live 集合 →
  // 一并清除。暂缺投影（codexState === null，如首帧 GET 在途）与 stale 过期
  // 视图都不判结束——不动 storage，等真实新鲜数据。
  useEffect(() => {
    if (codexState === null || codexState.stale) return;
    const prefix = `codex:pending-collapsed:${session.id}:`;
    const live = new Set(
      inboxPendingForCleanup.map(
        (p) => `codex:pending-collapsed:${session.id}:${p.requestKey}:${p.contextToken}`
      )
    );
    for (let i = window.sessionStorage.length - 1; i >= 0; i -= 1) {
      const key = window.sessionStorage.key(i);
      if (key && key.startsWith(prefix) && !live.has(key)) {
        window.sessionStorage.removeItem(key);
      }
    }
    setPendingCollapsed((prev) => {
      const next: Record<string, boolean> = {};
      let changed = false;
      for (const key of Object.keys(prev)) {
        if (key.startsWith(prefix) && !live.has(key)) {
          changed = true;
          continue;
        }
        next[key] = prev[key];
      }
      return changed ? next : prev;
    });
  }, [codexState, inboxPendingForCleanup, session.id]);

  const activeGroup =
    inbox.groups.find((group) => group.key === activeGroupKey) ??
    inbox.groups.find((group) => group.live.length > 0) ??
    inbox.groups[0] ??
    null;
  // T04（spec §3.2）：其余**有效**组（已答组已被 inbox 过滤，不计数）。
  const otherGroups = inbox.groups.filter((group) => group.key !== activeGroup?.key);
  useEffect(() => {
    if (activeGroupKey !== null && !inbox.groups.some((group) => group.key === activeGroupKey)) {
      setActiveGroupKey(null);
    }
  }, [activeGroupKey, inbox.groups]);

  // 已答组的旧 sessionStorage 锚只用于核对，不应跨组留存；在数据更新后清理。
  useEffect(() => {
    for (const group of groupCodexQuestions(codexState?.asyncQuestions ?? [])) {
      if (!group.allAnswered) continue;
      const first = group.members[0];
      window.sessionStorage.removeItem(
        `codex:group:${session.id}:${first.sourceTurnId}:${first.sourceItemId}`
      );
    }
  }, [codexState, session.id]);
  const [nqSendInfo, setNqSendInfo] = useState<SendInfo | null>(null);
  const nqHistoryActive = nqSendInfo !== null;
  const codexProjectionActive =
    !nqHistoryActive &&
    codexState !== null &&
    (codexState.availability === "controllable" ||
      codexState.availability === "send_only" ||
      codexState.availability === "read_only");
  const [preferCodexDisk, setPreferCodexDisk] = useState(false);
  const [showCodexSqlite, setShowCodexSqlite] = useState(false);
  useEffect(() => {
    setShowCodexSqlite(false);
    setPreferCodexDisk(false);
  }, [appForm, session.id, session.agentType, session.dshInstanceId]);
  const formalOnlyHistory = nqHistoryActive;
  const effectiveShowCodexSqlite = appForm && showCodexSqlite && !formalOnlyHistory;
  const canChooseCodexDisk =
    !formalOnlyHistory && codexProjectionActive && codexState?.stale === true && !!messages?.length;
  const codexProjectionBody =
    !formalOnlyHistory &&
    codexProjectionActive &&
    !effectiveShowCodexSqlite &&
    !(canChooseCodexDisk && preferCodexDisk);
  const axSendInfo =
    appForm && currentCodexSendInfo?.route === "desktop_ax" ? currentCodexSendInfo : null;
  // 一次性归属在 effect 提交后写入，render 只读已提交状态；不在 render 中写 ref，
  // 未提交的并发渲染不会污染后续 timeline/dock 归属。
  const [pendingAssignments, setPendingAssignments] = useState<Record<string, "timeline" | "dock">>(
    {}
  );
  useEffect(() => {
    setPendingAssignments((current) => {
      const next = { ...current };
      let changed = false;
      const messages = codex.turnActivity.messages;
      for (const pending of inbox.pending) {
        const assignmentKey = `${session.id}:${pending.requestKey}`;
        if (next[assignmentKey] !== undefined) continue;
        const exactMatches = messages.filter(
          (message) => message.turnId === pending.turnId && message.id === pending.itemId
        );
        const allItemMatches = messages.filter((message) => message.id === pending.itemId);
        next[assignmentKey] =
          pending.turnId != null &&
          pending.itemId != null &&
          exactMatches.length === 1 &&
          allItemMatches.length === 1
            ? "timeline"
            : "dock";
        changed = true;
      }
      return changed ? next : current;
    });
  }, [session.id, inbox.pending, codex.turnActivity.messages]);
  const pendingTimelineKeys = useMemo(
    () =>
      new Set(
        Object.entries(pendingAssignments).flatMap(([key, assignment]) =>
          assignment === "timeline" ? [key.slice(session.id.length + 1)] : []
        )
      ),
    [pendingAssignments, session.id.length]
  );
  const pendingForTimeline = useMemo(
    () => inbox.pending.filter((pending) => pendingTimelineKeys.has(pending.requestKey)),
    [inbox.pending, pendingTimelineKeys]
  );
  const pendingForDock = useMemo(
    () =>
      inbox.pending.filter(
        (pending) => pendingAssignments[`${session.id}:${pending.requestKey}`] === "dock"
      ),
    [inbox.pending, pendingAssignments, session.id]
  );
  // R07（能力事实同源 + 真实重连展示）：页面同版 `effectiveOperations` 是工具栏与
  // 适配详情**共同**的事实源。展示缓存按 `capabilityIdentity` 键控——同一完整目标
  // 在真实重连（stale、证据槽换代失配）期间沿用上次支持展示；identity 变化即清。
  // 纪律：展示缓存只补 `support`，`allowed`/`evidence`/`reasonCode` 一字不动。
  //
  // 为什么用 state（而不是 ref）：React 19 的 react-hooks/refs 禁止渲染期读 ref。
  // 缓存本身是"上一帧的结果"，用 state 承载 + 内容相等短路（避免自激重渲染）；
  // 会话归属随缓存一起记，换会话即视为无缓存（上一目标的展示事实不跨会话沿用）。
  const [codexDisplayCache, setCodexDisplayCache] = useState<{
    sessionId: string;
    cache: CapabilityDisplayCache;
  } | null>(null);
  const codexDisplay = useMemo(() => {
    const usable = codexDisplayCache?.sessionId === session.id ? codexDisplayCache.cache : null;
    return retainCapabilityDisplay(usable, codexState?.effectiveOperations, {
      stale: codexState?.stale === true,
    });
  }, [codexDisplayCache, codexState?.effectiveOperations, codexState?.stale, session.id]);
  useEffect(() => {
    const next =
      codexDisplay.cache === null ? null : { sessionId: session.id, cache: codexDisplay.cache };
    if (sameDisplayCache(codexDisplayCache, next)) return;
    setCodexDisplayCache(next);
  }, [codexDisplay, codexDisplayCache, session.id]);
  // Task 7：瞬态 Unsupported 只延迟**前端错误提示**（后端 contentState 即时、禁写/
  // stale/屏障不去抖）——过渡 164–382ms 不闪烁，持续异常 500ms 后如实显示。
  const showUnsupported = useDelayedUnsupported(
    session.id,
    codexProjectionActive && codexState?.contentState === "unsupported"
  );
  // 头部截断标记（Bug 1，M3 验收）：后端字节窗切掉文件头时为 true——
  // 即使本页条数 < limit 也存在更早内容，按钮必须可见
  const [error, setError] = useState<LoadError | null>(null);
  const [loading, setLoading] = useState(true);
  // 「加载更早消息」：limit 递增整页重拉（后端取文件序尾部 limit 条）
  const [limit, setLimit] = useState(PAGE_LIMIT);
  // 手动刷新信号（页头刷新按钮/错误重试）；F6 轮询同样 bump 此信号复用重拉链路
  const [refreshTick, setRefreshTick] = useState(0);
  const onCodexSendInfo = useCallback(
    (info: SendInfo | null) => {
      setCurrentCodexSendInfo(
        info ? { epoch: currentPairingEpoch(), sessionId: session.id, info } : null
      );
      setNqSendInfo(info?.route === "desktop_native_queue" ? info : null);
      if (info && (info.pairingScope || info.hostId)) {
        onEditScopeChange(JSON.stringify([info.pairingScope ?? null, info.hostId ?? null]));
      }
    },
    [onEditScopeChange, session.id]
  );
  /** **B2.4 修复轮 1（Important 5）**：composer 在 `submitted` 后请求立即重读
   *  消息（复用本页 `refreshTick` 既有读取链；不做新轮询协议）。 */
  const refreshMessagesNow = useCallback(() => setRefreshTick((t) => t + 1), []);
  // 折叠覆盖表：seq → 强制折叠/展开；缺省走默认折叠语义（见 isCollapsed）
  /** 折叠覆盖表：键 = 跨页稳定消息身份（seq 会随 limit 重排，不能当身份）。 */
  const [expandedOverride, setExpandedOverride] = useState<Map<string, boolean>>(new Map());
  // 过程一键折叠模式位（2026-10-04 修复「点了没反应」）：true = 全部过程消息
  // （thinking/tool-call/tool-result）**默认收起**——包括折叠之后新到达的消息
  // （sticky，不随 10s 轮询翻回）。单条 override 优先级仍最高。
  const [processAllCollapsed, setProcessAllCollapsed] = useState(false);
  // 计划反馈态（2026-10-04 计划批准卡）：审批卡反馈入口 start 成功（终端已进
  // 反馈编辑态）→ 置位，dock 里换渲染 PlanFeedbackBar（审批卡随状态转黄自然
  // 卸载，反馈条独立存活；发送成功/收起即复位）。仅前端持有——会话切换即清，
  // 刷新后不恢复（终端直接打字即可，如实登记的已知边界）。
  const [planFeedbackActive, setPlanFeedbackActive] = useState(false);
  // 计划反馈态随会话切换复位（跨会话串态防线——与卡片 key 重挂同口径）
  useEffect(() => {
    setPlanFeedbackActive(false);
  }, [session.id]);
  /** T06 修复：发送区是否需要用户处理（由 MessageComposer / ZcodeControlPanel
   *  的既有阻断态上报）。乙隐藏时工作区据此强调「进入对话」入口。 */
  const [conversationAttention, setConversationAttention] = useState(false);
  // 换会话不沿用上一会话的注意力态（生产路径以 key 重挂为主，这里作纵深防线）
  useEffect(() => {
    setConversationAttention(false);
  }, [session.id]);
  // 上报给工作区外壳（可选回调；独立渲染路径无订阅者时零行为）
  useEffect(() => {
    onConversationAttentionChange?.(conversationAttention);
  }, [conversationAttention, onConversationAttentionChange]);
  // 该会话涉及的文件（/session-files 提取结果，M3+）：一份数据两用——
  // fileEntries 驱动文件面板列表，派生 Set 驱动正文路径链接化
  const scopedFiles = session.agentType === "opencode" && windowScoped;
  const fileHost = expectedHostId ?? currentConfirmedHostId();
  const fileBinding = scopedFiles ? (currentNative?.bindingToken ?? undefined) : undefined;
  const [fileReadBlocked, setFileReadBlocked] = useState(false);
  const readScope = JSON.stringify([sessionPairingEpoch, windowReadEpoch, windowDetached]);
  const [verifiedReadScope, setVerifiedReadScope] = useState(readScope);
  const reportFileReadBlocked = useCallback(
    (blocked: boolean) => {
      setFileReadBlocked(blocked);
      if (!blocked && currentNative) setVerifiedReadScope(readScope);
    },
    [readScope, currentNative]
  );
  const fileUnavailable =
    scopedFiles &&
    (windowDetached ||
      fileReadBlocked ||
      verifiedReadScope !== readScope ||
      !session.windowIdentity?.trim() ||
      (fileBinding !== undefined && !fileBinding.trim()));
  const fileOwner = scopedFiles
    ? JSON.stringify([fileHost, sessionIdentityKey(session), fileBinding, readScope])
    : undefined;
  const [fileResult, setFileResult] = useState<{
    owner?: string;
    entries: SessionFileEntry[];
    rejected?: boolean;
    error?: string;
  }>({ entries: [] });
  const fileResultCurrent = !fileUnavailable && fileResult.owner === fileOwner;
  const fileEntries = useMemo(
    () => (fileResultCurrent ? fileResult.entries : []),
    [fileResultCurrent, fileResult]
  );
  const fileRejected = scopedFiles && fileResultCurrent && fileResult.rejected === true;
  const fileError = fileUnavailable
    ? "mobile.preview.errWindowChanged"
    : fileResultCurrent
      ? fileResult.error
      : undefined;
  const [fileMedia, setFileMedia] = useState<DshMediaReference[]>([]);
  const [fileTruncated, setFileTruncated] = useState(false);
  // 子 agent 全量名单（观察台 §二）：单一数据源供三处消费——chip（过滤 running）/
  // 文件面板卡区（全量绿灰点）/ 详情对话框（status 查询）。拉取 effect 在下方
  // 文件表拉取旁；**finished 只付首拉一次**（tick 冻结为 0，见 effect 注）；
  // 失败静默保留上一份（不闪断），首拉失败维持 null（卡区/chip 不渲染）
  const [subagentList, setSubagentList] = useState<SubagentView[] | null>(null);
  // H11：控制台入口——**新浏览上下文**打开，原页面 URL/滚动/草稿一律不变。
  // 打开失败如实提示，不假装已打开；弹窗被拦截时给出可操作说明。
  const [consoleOpening, setConsoleOpening] = useState(false);
  const [consoleError, setConsoleError] = useState<string | null>(null);
  // T3（spec §5.1）：弹窗被拦截时的「在新页面打开」兜底链接（相对能力路径）。
  const [consoleFallback, setConsoleFallback] = useState<string | null>(null);
  const subagentTick = session.status === "finished" ? 0 : refreshTick;
  // 追溯档位（M3+ 用户裁决 3）：面板三档 200/500/1000，切档重拉。
  // T05 起初值来自会话工作区（切会话 / 离开返回保留用户选过的档位）
  const [fileScope, setFileScope] = useState<number>(() => workspaceState.fileScope);
  /** 当前文件拉取完成的「会话身份|档位」标记：预览目标校验只认**本会话本档位**
   *  的成功载荷（拉取失败/旧会话残留不得误判目标已失效） */
  const [filesLoadedFor, setFilesLoadedFor] = useState<string | null>(null);
  /** 子 agent 名单成功拉取的会话身份（null = 尚未成功拉过） */
  const [subagentLoadedFor, setSubagentLoadedFor] = useState<string | null>(null);
  // 初值 true（2026-10-27 横竖屏自适应配套）：横屏进详情会**立即挂载文件看板**，
  // 初值 false 会先闪一帧「该范围内未发现文件」（FilePanel 的 panel-empty 判据是
  // entries 为空 ∧ 非 loading）。下方拉取 effect 挂载即置 true、finally 置 false，
  // 改初值只消除首帧空态，不改变任何时序。顺带修掉手动开面板的同款闪帧。
  const [fileLoading, setFileLoading] = useState(true);
  // ===== Task 7：文件池合并与五页反向定位 =====
  // 引用范围 = 当前显示窗口（尾窗 + 已滚出的保留缓冲）+ Task 5 预算内更早页：
  // `boundedCodexHistoryWindow` 在这里只做边界收敛的便利——保留缓冲必须并入，
  // 否则接缝消息在列表里看得见、却不参与来源排序；第六页及更早即使被注入缓存
  // 也不参与。
  const fileReferenceRange = useMemo(
    () =>
      projectionIsCurrent
        ? boundedCodexHistoryWindow(
            codex.state?.messages ?? [],
            codex.historyPages,
            codex.state?.historyToken ?? "",
            codex.retained
          )
        : [],
    [codex.state, codex.historyPages, codex.retained, projectionIsCurrent]
  );
  /** 文件面板视图：后端条目 + 缺失结构化引用；来源优先级/已修改标志保持后端口径，
   *  排序按本次范围内的最近引用倒序（其余条目保持后端相对顺序）。 */
  const fileView = useMemo(
    () => buildArtifactFileView(fileEntries, fileReferenceRange, session.projectPath ?? undefined),
    [fileEntries, fileReferenceRange, session.projectPath]
  );
  /** T09：通用会话的投影视图——反查与正文点击共用同一套稳定消息身份。
   *  只提供定位需要的只读事实（不冒充 Codex 能力，也不参与渲染正文）。 */
  const genericProjection = useMemo<ThreadProjection | null>(() => {
    if (codexProjectionActive || messages === null) return null;
    const keys = stableMessageKeys(
      messages.map((message) => ({
        role: message.role ?? "",
        kind: message.kind,
        ts: message.ts ?? null,
        content: message.content ?? "",
        toolName: message.toolName ?? null,
        toolArgs: message.toolArgs ?? null,
      }))
    );
    return {
      threadId: `generic:${session.id}`,
      revision: null,
      stale: false,
      availability: "read_only",
      capabilities: {
        send: false,
        state: false,
        command: false,
        permissions: false,
        blockingInput: false,
        interrupt: false,
      },
      runtimeStatus: "idle",
      contentState: "ready",
      messages: messages.map((message, index) => ({
        id: keys[index] ?? `seq:${message.seq}`,
        role: message.role,
        kind: message.kind,
        text: message.content,
        ts: message.ts,
        toolName: message.toolName ?? null,
        toolArgs: message.toolArgs ?? null,
      })),
      truncated: false,
      historyToken: "",
      pending: [],
    };
  }, [codexProjectionActive, messages, session.id]);

  /** 五页定位状态机（纯逻辑在 useArtifactJump；本组件只接线、切布局与高亮）。 */
  const artifactJump = useArtifactJump({
    sessionId: session.id,
    state: codexState ?? genericProjection,
    historyPages: codexProjectionActive ? codex.historyPages : [],
    retained: codexProjectionActive ? codex.retained : [],
    loadEarlier: codex.loadEarlier,
    fileEntries,
    projectPath: session.projectPath ?? undefined,
  });
  // C09 折叠定位：目标消息若收在折叠过程段里，DOM 节点不存在——先让
  // TurnActivityGroup 揭示所属段与条目，再等节点出现后滚动。token 区分新旧动作：
  // 旧动作收尾只清自己的揭示目标，不误清新动作。
  const revealTokenRef = useRef(0);
  const [revealTarget, setRevealTarget] = useState<{
    token: number;
    seq?: number;
    messageId?: string;
  } | null>(null);
  const beginReveal = useCallback((target: { seq?: number; messageId?: string }): number => {
    const token = revealTokenRef.current + 1;
    revealTokenRef.current = token;
    if (target.messageId !== undefined) {
      // 通用消息与原生 TurnActivityGroup 共用 reveal 起点：generic 的 messageId
      // 就是 stableMessageKeys 键，先强制展开再等待正文节点；原生仍消费 revealTarget。
      setExpandedOverride((previous) => {
        if (previous.get(target.messageId as string) === false) return previous;
        const next = new Map(previous);
        next.set(target.messageId as string, false);
        return next;
      });
    }
    setRevealTarget({ ...target, token });
    return token;
  }, []);
  const endReveal = useCallback((token: number) => {
    setRevealTarget((current) => (current !== null && current.token === token ? null : current));
  }, []);
  // 字号档位（T07）：与远程设置页共用按配对主机隔离的本地偏好；只影响内容缩放
  const remotePreferences = useSyncExternalStore(
    subscribeRemotePreferences,
    currentRemotePreferences,
    currentRemotePreferences
  );
  // UI-2：正文侧仍消费派生倍率（data-font-scale / mobile.css 的 --cb-font-scale）
  const fontScale = remotePreferences.fontScale;
  // 书签表（M3+）：初值从模块级 store 读——SessionDetail 卸载重挂后仍恢复
  const bookmarkSessionKey =
    session.windowIdentity || session.dshInstanceId
      ? JSON.stringify([
          session.agentType,
          session.id,
          session.windowIdentity,
          session.dshInstanceId,
        ])
      : session.id;
  const [bookmarks, setBookmarks] = useState<Bookmark[]>(() => listBookmarks(bookmarkSessionKey));
  // 跳转失败提示（书签指向更早范围，当前窗口内找不到）
  const [bookmarkJumpMiss, setBookmarkJumpMiss] = useState(false);
  /** 正文揭示超时或本轮页读取失败，均与「已到最早」不同；不谎报已定位。 */
  const [bookmarkJumpFailed, setBookmarkJumpFailed] = useState(false);
  /** C09：会话哨兵（布局期同步更新）——延后的揭示/滚动续体必须核对会话，
   *  切会话后旧目标的迟到帧不得抢走新会话的滚动位置。 */
  const sessionIdRef = useRef(session.id);
  useLayoutEffect(() => {
    sessionIdRef.current = session.id;
  }, [session.id]);
  // 方向判定（2026-10-27 用户裁决 U1：宽 > 高 × 1.2 = 横屏，其余竖屏）：默认布局与
  // 分辨率变化时的重置都以它为唯一依据；变化监听见下方「方向变化」effect
  const viewportKind = useViewportKind();
  // 预览态初值（T05）：优先恢复会话工作区里的目标；该会话从未决定过预览开合时
  // 才按当前方向给默认（横屏 = 右栏文件看板 + 左右分屏；竖屏 = null = 聊天框）。
  // previewInitialized 区分「用户主动关掉预览」（preview=null 且 initialized=true）
  // 与「首次进入」——前者返回会话时保持关闭，不被默认布局重新撑开。
  // N06：该会话的只读模型摘要（DSH 专属；缺失 = 无证不显示）。
  const [dshModelSummary, setDshModelSummary] = useState<DshModelSummary | null>(null);
  const [codexPendingCards, setCodexPendingCards] = useState<PendingCardSnapshot[]>([]);
  const [preview, setPreview] = useState<PreviewState | null>(() =>
    workspaceState.previewInitialized ? workspaceState.preview : defaultPreviewFor(viewportKind)
  );
  /** 预览目标已失效的可见原因（T05）：校验发现文件/子 agent 不存在时置位，
   *  面板已退回文件列表；用户关闭提示或打开新目标即清除。 */
  const [previewStale, setPreviewStale] = useState(false);
  const previewTriggerRef = useRef<HTMLElement | null>(null);
  /** C13：预览地址（含 messageId / fragment / lineRange）——点击正文链接时缓存，
   *  反查用它精确定位到原消息。`owner` 防换工作区后旧地址串场。 */
  const previewAddress = preview?.address ?? null;
  /** 正文点击先上报完整地址、再调用 openFile（后者不在参数里带地址）——这里暂存
   *  上报的地址，供紧随其后的 openFile 认领，避免 messageId/nodeIdentity 被丢弃。 */
  const reportedArtifactAddressRef = useRef<ArtifactAddress | null>(null);
  /** 用户是否已对预览做过明确选择（开/关/切 sheet/切布局）。false 时写回的
   *  previewInitialized 也是 false——首次进入按方向给默认布局，方向变化后重新
   *  计算；只有用户动作才把「当前开合」固定到会话上。 */
  const previewTouchedRef = useRef(workspaceState.previewInitialized);
  /** T05：是否还需要对**从会话工作区恢复的预览目标**做有效性校验。
   *  只校验「返回会话时恢复的目标」——用户当场打开的目标可能来自消息正文链接 /
   *  计划文件（不在 /session-files 表里），不能按文件表判死。首次挂载若恢复了
   *  具体目标则置 true；任何用户显式开/关/切目标后置 false。 */
  const previewValidationPendingRef = useRef(
    workspaceState.previewInitialized &&
      workspaceState.preview !== null &&
      workspaceState.preview.open.kind !== "none"
  );
  /** Task 7：定位动作在窄屏关闭的全屏预览快照——失败/结束后可原样返回；
   *  宽屏分屏下预览仍在，快照为 null（不需要返回入口）。 */
  const [jumpReturnPreview, setJumpReturnPreview] = useState<PreviewState | null>(null);
  /** Task 7：命中高亮的计时器与已标记 DOM 节点（清理时逐个摘属性）。 */
  const jumpHighlightTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const jumpHighlightNodesRef = useRef<HTMLElement[]>([]);
  // 文件栏占比（可拖分隔条，需求 2026-09-16）：两形态各自保留用户拖出的比例。
  // T05 起初值来自会话工作区（默认 0.5，与旧版 h-1/2 / w-1/2 观感一致）
  const [fileRatioV, setFileRatioV] = useState(() => workspaceState.fileRatioV);
  const [fileRatioH, setFileRatioH] = useState(() => workspaceState.fileRatioH);
  // 分屏容器 ref：拖动换算的尺寸来源（SplitHandle 内取 getBoundingClientRect）
  const splitRef = useRef<HTMLDivElement>(null);
  // 消息区 ref（滚动到底 / 加载更早的位置锚定）
  const messageAreaRef = useRef<HTMLDivElement>(null);
  /** T05：挂载时从会话工作区取一次阅读锚点（后续 effect 只读 ref，避免滚动写回
   *  自身触发 effect 重跑把用户又拽回锚点） */
  const initialScrollRef = useRef({
    scrollTop: workspaceState.scrollTop,
    followBottom: workspaceState.followBottom,
  });
  /** 首次消息落地是否已做过「恢复锚点 / 落底」对齐（每会话每挂载只做一次） */
  const restoredScrollRef = useRef(false);
  /** 最近一次滚动采样（滚动节流写回 + 卸载/返回看板 flush 共用） */
  const lastScrollPosRef = useRef<{ scrollTop: number; followBottom: boolean } | null>(null);
  /** 滚动写回节流（250ms；滚动本身不因节流丢最后位置——卸载/返回时 flush） */
  const scrollWriteAtRef = useRef(0);
  const scrollWriteTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  // 待回补的滚动锚（加载更早前记录；非 null 表示下次数据落地要做位置补偿）
  const pendingScrollRef = useRef<{ prevHeight: number; prevTop: number } | null>(null);
  // 「跳到最新」按钮显隐（2026-09-20）：距底超过阈值才出现。由滚动容器的
  // onScroll 驱动（此前消息区没有 onScroll 监听）；不动 pollFollowRef——
  // P2-B 的轮询前采样语义保持原样
  const [showJump, setShowJump] = useState(false);
  // 「跳到顶部」浮动钮显隐（距顶超阈值；2026-09-20 归档对齐批与归档页同款交互）
  const [showJumpTop, setShowJumpTop] = useState(false);
  // P2-B：下一次数据落地是否「跟随落底」的信号（等价于落底函数的 follow 参数）——
  // 轮询 tick 刷新前采样贴底状态写入；手动刷新（retry）置 true 无条件落底；
  // 初值 true 使首次加载落底。ref 而非 state：纯信号不驱动渲染
  const pollFollowRef = useRef(true);
  // T05：工作区 key 变化（父层未通过 key 强制重挂时）重新取该会话的初值——
  // 生产路径 App 会给 SessionDetail 加 key，实际以重挂为主；这里作为同实例
  // 切会话的纵深防线，保证 A 的预览/档位/阅读锚点不会留在 B 上。
  // C13：用 state 记录预览当前所属的 workspace key。工作区 key 已变但重置 effect
  // 尚未跑完的同一渲染帧里，同步渲染默认预览，禁止把旧会话的预览目标交给新的
  // session（否则 FilePreview 会以「新会话 + 旧路径」发一次错误目标的 /file 读取）。
  // 生产 App 以 key 重挂为主，这是纵深防线；用 state 而非 ref，避免 render 期读 ref。
  const [previewOwnerKey, setPreviewOwnerKey] = useState(activeWorkspaceKey);
  const scopedPreview = scopedFiles && preview?.open.kind === "file";
  const fileOwnerCurrent =
    !scopedPreview || (!fileUnavailable && !fileRejected && preview.fileOwner === fileOwner);
  const previewOwnerCurrent = previewOwnerKey === activeWorkspaceKey && fileOwnerCurrent;
  // 恢复前等同窗视图核实原绑定；首次旧快照缺少身份则回清单，不借新绑定重读。
  useLayoutEffect(() => {
    if (
      fileOwnerCurrent ||
      (!fileUnavailable && !fileRejected && currentNative === null && preview?.fileOwner)
    )
      return;
    previewValidationPendingRef.current = false;
    setPreview(
      (p) =>
        p && {
          ...p,
          open: { kind: "none" },
          backToList: false,
          address: null,
          fileOwner: undefined,
        }
    );
    setPreviewStale(true);
  }, [fileOwnerCurrent, fileUnavailable, fileRejected, currentNative, preview]);
  useLayoutEffect(() => {
    if (
      scopedFiles &&
      (fileUnavailable || fileRejected || jumpReturnPreview?.fileOwner !== fileOwner)
    )
      setJumpReturnPreview(null);
  }, [scopedFiles, fileUnavailable, fileRejected, fileOwner, jumpReturnPreview]);
  useEffect(() => {
    if (previewOwnerKey === activeWorkspaceKey) return;
    setPreviewOwnerKey(activeWorkspaceKey);
    const next = workspaceStateRef.current;
    setPreview(next.previewInitialized ? next.preview : defaultPreviewFor(viewportKind));
    setFileScope(next.fileScope);
    setFileRatioV(next.fileRatioV);
    setFileRatioH(next.fileRatioH);
    setPreviewStale(false);
    previewValidationPendingRef.current =
      next.previewInitialized && next.preview !== null && next.preview.open.kind !== "none";
    previewTouchedRef.current = next.previewInitialized;
    restoredScrollRef.current = false;
    initialScrollRef.current = {
      scrollTop: next.scrollTop,
      followBottom: next.followBottom,
    };
    lastScrollPosRef.current = null;
    pollFollowRef.current = true;
    if (scrollWriteTimerRef.current !== null) {
      clearTimeout(scrollWriteTimerRef.current);
      scrollWriteTimerRef.current = null;
    }
  }, [activeWorkspaceKey, previewOwnerKey, viewportKind]);
  // 当前形态对应的占比与写回口（横向/纵向各记一份，来回切换不丢用户拖出的比例）
  const fileRatio = preview?.mode === "split-h" ? fileRatioH : fileRatioV;
  const setFileRatio = preview?.mode === "split-h" ? setFileRatioH : setFileRatioV;

  // 总结模式（P9）：会话已结束/空闲 → 只显最后 assistant 总结，过程消息自动折叠
  const isSummary = session.status === "idle" || session.status === "finished";

  // 丁T2：**计划待确认预期态**（详情页挂载门的数据源）——codex/kimi 的计划提案不落
  // Waiting，仅靠 `status === "waiting"` 门会让审批卡永不挂载（问题 4 的挂载面根因）。
  // 判据与后端 `remote::api::plan_pending_tail_index` 同源同口径（见上方 isPlanPending
  // 注释）；此处**只放宽门**，可用性仍由后端载荷的 `available` 裁决（卡自隐兜底）。
  //
  // **只排除 `finished`，不用 isSummary**（丁T2 复评 F3-1，Critical 修复）：
  // **codex 计划提案后的真机状态是 Idle**（`assistant(<proposed_plan>)` → `task_complete`
  // → `TurnEnd → Idle`；codex 的兜底红已废，`codex_parser` 不落 Waiting）。而 `isSummary`
  // （`:360`）把 idle 也算「已聊完」→ 首版实现下 `planPending` 恒 false →
  // **审批卡永不挂载，后端算出的 `available=true` 没有消费方**。
  //
  // 为什么 `finished` 仍排除：那是**会话真的结束**（进程退出/归档），重进详情不必再打
  // GET；`idle` 只是「当前无回合在跑」——恰恰是「终端在等一个计划确认」的常态（模型停下
  // 来等用户），必须挂载。
  //
  // **不动 `isSummary` 本身**（它还管总结模式的消息折叠，既有行为一概保持）——
  // 本处只在挂载门这一处换判据。
  //
  // **窗口差异（复评 M1）**：前端吃的是详情页**已拉取**的整页消息（200/1000 条），
  // 后端 `approve_options_scan` 读的是 40 条尾部窗口（性能面——审批端点不该拉整页）。
  // 判据同源同形，仅窗口不同。**两种窗口差异后果各异，如实申报**：
  // - 前端窗口**更长**时可能多挂一次卡（后端看不到那条计划 → 回 `available=false`）
  //   → 卡片按自隐契约立刻消失，代价是**一次多余 GET**，不是错误界面；
  // - 前端窗口**更短**时（用户点过「加载更早」会到 1000 条，反之首屏 200 > 40）
  //   实际不可能短于后端——前端首屏就是 200 条 > 40。
  // 即差异只会造成「多一次 GET」，不会造成「卡片挂着但点了报错」（后者由 POST 门
  // 与 GET 同口径保证）。
  const planPending = useMemo(
    () => session.status !== "finished" && isPlanPending(messages, session.agentType),
    [session.status, messages, session.agentType]
  );
  // ApproveCard 挂载门：红灯 ∨ 计划预期态（两个**并列**的门，不互相削弱——
  // waiting 门仍是审批红灯的入口，T1 裁决未动；预期态门是 codex/kimi 计划确认的
  // 唯一入口，两者都经同一张卡的 `available` 数据门做最终裁决）
  //
  // ZCode 例外（R1）：ZCode 的审批/问答**只**消费官方协议的原生 pending（由
  // `ZcodeControlPanel` 渲染），旧 CLI 卡（终端屏读 + `/session-approve-options`
  // + `/session-question` + 终端按键注入）对 ZCode 一律不挂载——两套卡并存会出现
  // 「官方卡可答、旧只读卡残留在上方」的现场缺陷，且旧链路的写动作对 ZCode 不可达。
  const isZcodeSession = session.agentType === "zcode";
  const approveMounted =
    session.agentType !== "dsh" && !isZcodeSession && (session.status === "waiting" || planPending);

  const nativeHistoryReload = useRef<(() => void) | null>(null);
  const handleNativeSnapshot = useCallback((next: PublicNativeView) => {
    const area = messageAreaRef.current;
    if (previousNativeSnapshot.current?.sessionId === next.sessionId && area) {
      pollFollowRef.current = isNearBottom(area);
    }
    previousNativeSnapshot.current = next;
    setNativeSnapshot(next);
    // 不完整原生读可能只有最早前缀：同次 SSE 立即刷新可靠尾部。
    if (!next.complete) nativeHistoryReload.current?.();
  }, []);

  // OpenCode 的高频原生通知只合并为一次待刷新；当前有效尾部必须先落地。
  // 会话/limit 改变才淘汰这一读取代际，其它 CLI 保留原有刷新语义。
  const lastNativeHistoryTick = useRef(refreshTick);
  useEffect(() => {
    if (session.agentType !== "opencode" || windowScoped) return;
    let alive = true;
    const pairingEpoch = currentPairingEpoch();
    let inflight = false;
    let pending = false;
    let pageRead: MessagePageRead | null = null;
    const load = () => {
      if (!alive || !isPairingEpochCurrent(pairingEpoch)) return;
      if (inflight) {
        pending = true;
        return;
      }
      inflight = true;
      setLoading(true);
      setError(null);
      const read = beginMessageRead(contentIdentity, limit);
      pageRead = read;
      fetchSessionMessages(session.agentType, session.id, limit, {
        expectedHostId: expectedHostId ?? currentConfirmedHostId(),
      })
        .then((pg) => {
          if (!alive || !isPairingEpochCurrent(pairingEpoch)) return;
          setMessagesState({
            ...read,
            messages: pg.messages,
            codexSavedSource: pg.codexSavedSource,
            truncated: pg.truncated,
          });
        })
        .catch((e: unknown) => {
          if (alive && isPairingEpochCurrent(pairingEpoch)) {
            endMessageRead(read, true);
            setError({ status: e instanceof ApiError ? e.status : null });
          }
        })
        .finally(() => {
          endMessageRead(read);
          if (!alive || !isPairingEpochCurrent(pairingEpoch)) return;
          inflight = false;
          setLoading(false);
          if (pending) {
            pending = false;
            load();
          }
        });
    };
    nativeHistoryReload.current = load;
    load();
    return () => {
      alive = false;
      pending = false;
      if (pageRead !== null) endMessageRead(pageRead);
      nativeHistoryReload.current = null;
    };
  }, [
    session.agentType,
    session.id,
    limit,
    windowScoped,
    expectedHostId,
    contentIdentity,
    beginMessageRead,
    endMessageRead,
  ]);

  // 宿主等待决定时看板也可能仍为运行中，按当前状态重新取证。
  const dshWaitingScope =
    session.agentType === "dsh" && session.dshInstanceId && !isSummary
      ? JSON.stringify([expectedHostId, session.dshInstanceId, session.id, session.status])
      : null;
  const [approvalScope, setApprovalScope] = useState<string | null>(null);

  // 消息流拉取：挂载 / limit 变化 / 手动刷新时重拉（整页替换；M3 不做增量追加
  // 与滚动位置保持——「加载更多」按钮替代无限滚动的裁决即含此简化）
  const messagesRequestRef = useRef(0);
  useEffect(() => {
    if (!dshWaitingScope) setApprovalScope(null);
    if (session.agentType === "opencode") {
      if (lastNativeHistoryTick.current !== refreshTick) nativeHistoryReload.current?.();
      lastNativeHistoryTick.current = refreshTick;
      return;
    }
    let alive = true;
    const reqId = ++messagesRequestRef.current;
    const read = beginMessageRead(contentIdentity, limit);
    setLoading(true);
    setError(null);
    const pairingEpoch = currentPairingEpoch();
    fetchSessionMessages(session.agentType, session.id, limit, {
      expectedHostId: expectedHostId ?? currentConfirmedHostId(),
      instanceId: session.dshInstanceId,
      codexSavedSource: effectiveShowCodexSqlite ? "thread_history" : undefined,
    })
      .then((pg) => {
        if (!alive || reqId !== messagesRequestRef.current || !isPairingEpochCurrent(pairingEpoch))
          return;
        setMessagesState({
          ...read,
          messages: pg.messages,
          codexSavedSource: pg.codexSavedSource,
          truncated: pg.truncated,
        });
        setDshModelSummary(pg.dshModelSummary ?? null);
        setCodexPendingCards(pg.pendingCards ?? []);
        setApprovalScope(dshWaitingScope);
      })
      .catch((e: unknown) => {
        if (alive && reqId === messagesRequestRef.current && isPairingEpochCurrent(pairingEpoch)) {
          endMessageRead(read, true); // 409 即使不挂通用错误，也是真实失败页。
          setApprovalScope(null);
        }
        if (
          alive &&
          reqId === messagesRequestRef.current &&
          isPairingEpochCurrent(pairingEpoch) &&
          !(e instanceof ApiError && e.status === 409)
        )
          setError({ status: e instanceof ApiError ? e.status : null });
      })
      .finally(() => {
        endMessageRead(read);
        if (alive && reqId === messagesRequestRef.current && isPairingEpochCurrent(pairingEpoch))
          setLoading(false);
      });
    return () => {
      alive = false;
      endMessageRead(read);
    };
  }, [
    session.agentType,
    session.id,
    limit,
    refreshTick,
    session.dshInstanceId,
    expectedHostId,
    dshWaitingScope,
    appForm,
    effectiveShowCodexSqlite,
    contentIdentity,
    beginMessageRead,
    endMessageRead,
  ]);

  // F6：页面可见期间每 10s 静默轮询刷新会话内容。复用 refreshTick 信号走上方既有
  // 重拉链路（拉取 / alive 清理 / 错误态单点），手动刷新与看板 SSE 均零改动。
  // 节奏形态：interval 挂载即装但首拍在 +10s（不立即触发）——与挂载首拉天然错开，
  // 无双触发；hidden 时暂停（清 interval），visibilitychange 恢复可见先立即补刷一次
  // （追回隐藏期间错过的更新）再重启 10s 节奏。卸载清理 interval + 监听，无泄漏。
  useEffect(() => {
    const tick = () => {
      // P2-B：刷新前对消息滚动容器采样贴底状态——贴底（距底 <120px）该次刷新
      // 数据落地后跟随落底；上翻阅读时刷新不改变滚动位置（ref 为 null 时按
      // 贴底处理，保留旧版无条件落底行为）
      const el = messageAreaRef.current;
      if (!nativeConversation) pollFollowRef.current = el === null || isNearBottom(el);
      setRefreshTick((t) => t + 1);
      // P1-4：同一拍推进 send-info 刷新信号（复用既有信号与轮询面，不新增轮询）——
      // DSH 恢复等后端真实状态变化在一个轮询周期内反映到发送就绪态（输入框不再
      // 停在灰色直到手动刷新）；composer 侧仍以 send-info 响应为唯一权威。
      setSendInfoTick((t) => t + 1);
    };
    let timer: ReturnType<typeof setInterval> | null = null;
    const stop = () => {
      if (timer !== null) {
        clearInterval(timer);
        timer = null;
      }
    };
    const onVisibility = () => {
      if (document.visibilityState === "hidden") {
        stop(); // 隐藏：暂停轮询
      } else {
        tick(); // 恢复可见：立即补刷一次再续节奏
        if (timer === null) timer = setInterval(tick, DETAIL_REFRESH_MS);
      }
    };
    if (document.visibilityState !== "hidden") {
      timer = setInterval(tick, DETAIL_REFRESH_MS);
    }
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      stop();
      document.removeEventListener("visibilitychange", onVisibility);
    };
  }, [session.agentType, session.id, nativeConversation]);

  // 文件表拉取（M3+）：挂载 / 切档时重拉。挂载那次（scope=200）即面板首次打开
  // 复用的数据（一次拉取两用，用户裁决 3 的附带口径）；失败已由 api 层静默降级。
  //
  // N04：面板**已打开**时，宿主在会话里写入新文件（工具改写）也必须自己出现——
  // 旧实现只在挂载/切档时拉一次，用户得切追溯档或重开面板才看得到。这里复用既有
  // 正文刷新周期（`refreshTick`，10s + 可见性补拍，不新增定时器），并且只在面板
  // 打开（或首次挂载/切档）时拉取，隐藏与关闭零增量请求。
  //
  // 迟到响应防串：请求序号 + 目标哨兵（实例/窗口身份/会话/档位）。只有最新一次
  // 请求且目标未变才落地；换实例、换窗口、换会话、换档位后旧回包一律丢弃，不会把
  // B 的列表写进 A。
  //
  // P3-4b（Windows OpenCode 逐窗）：窗口卡（`windowIdentity` 在场）也走同一拉取，
  // 把身份透传给后端按该窗已验原生 directory 提取；旧实现此处 `windowScoped`
  // 早退会让窗口详情页永远拿不到文件面板数据。失败仍按 api 层既有静默降级展示
  // （空表/预览错误态），不做「去掉身份再按全局库重试」的跨窗猜目录。
  const filePanelOpen = preview !== null && preview.sheet === "files";
  // 面板打开期间跟随正文刷新周期；关闭时钉在 0（依赖数组需可静态分析的标量）。
  const fileRefreshTick = filePanelOpen ? refreshTick : 0;
  const fileRequestSeq = useRef(0);
  const fileTargetRef = useRef<string>("");
  // 单文件/附件已明确拒绝本次读取。在途的同窗清单不能以迟到的成功重新放开它。
  const rejectFileRead = useCallback(
    (reason: FileReadRejection) => {
      ++fileRequestSeq.current;
      setFileLoading(false);
      setFilesLoadedFor(null);
      setFileResult({
        owner: fileOwner,
        entries: [],
        rejected: true,
        error: `mobile.preview.${reason}`,
      });
    },
    [fileOwner]
  );
  useEffect(() => {
    if (fileUnavailable) {
      setFileResult((previous) =>
        previous.owner === fileOwner && previous.rejected ? previous : { entries: [] }
      );
      setFilesLoadedFor(null);
      setFileLoading(false);
      return;
    }
    const target = JSON.stringify([
      fileOwner,
      session.agentType,
      session.dshInstanceId ?? null,
      session.windowIdentity ?? null,
      session.id,
      fileScope,
    ]);
    fileTargetRef.current = target;
    const seq = ++fileRequestSeq.current;
    let alive = true;
    setFileLoading(true);
    setFilesLoadedFor(null);
    const pairingEpoch = currentPairingEpoch();
    fetchSessionFiles(session.agentType, session.id, fileScope, {
      expectedHostId: fileHost,
      instanceId: session.dshInstanceId,
      windowIdentity: session.windowIdentity,
      expectedBinding: fileBinding,
    })
      .then((pg) => {
        if (!alive || !isPairingEpochCurrent(pairingEpoch)) return;
        // 双重哨兵：卸载/目标变化 + 请求序号（并发时只认最后一次）。
        if (fileTargetRef.current !== target || seq !== fileRequestSeq.current) return;
        // 降级空表没有核实身份，不能解除这个原窗已经收到的明确拒绝。
        setFileResult((previous) =>
          pg.degraded && previous.owner === fileOwner && previous.rejected
            ? previous
            : {
                owner: fileOwner,
                entries: pg.files,
                error: scopedFiles && pg.degraded ? "mobile.preview.errLoadFailed" : undefined,
              }
        );
        setFileMedia(pg.media ?? []);
        setFileTruncated(pg.truncated);
        // 成功载荷标记（预览校验只认本会话本档位的**非降级**成功拉取；
        // degraded=true = 网络/HTTP 失败伪造的空表，不能当权威名单用）
        if (!pg.degraded) {
          setFilesLoadedFor(`${session.agentType}:${session.id}|${fileScope}`);
        }
      })
      .catch((e: unknown) => {
        if (
          !scopedFiles ||
          !alive ||
          seq !== fileRequestSeq.current ||
          !isPairingEpochCurrent(pairingEpoch)
        )
          return;
        const reason = e instanceof ApiError ? e.message : "";
        setFileResult((previous) =>
          reason === "host_unverified" && previous.owner === fileOwner && previous.rejected
            ? previous
            : {
                owner: fileOwner,
                entries: [],
                rejected: reason !== "host_unverified",
                error:
                  e instanceof ApiError && e.status === 403
                    ? `mobile.preview.${fileReadRejection(e.status, e.data) ?? "errAccessUnverified"}`
                    : reason === "host_changed"
                      ? "mobile.preview.errHostChanged"
                      : reason === "host_unverified"
                        ? "mobile.preview.errHostUnverified"
                        : "mobile.preview.errWindowChanged",
              }
        );
      })
      .finally(() => {
        if (alive && seq === fileRequestSeq.current && isPairingEpochCurrent(pairingEpoch))
          setFileLoading(false);
      });
    return () => {
      alive = false;
    };
  }, [
    session.agentType,
    session.id,
    session.dshInstanceId,
    session.windowIdentity,
    fileScope,
    fileUnavailable,
    fileOwner,
    fileBinding,
    fileHost,
    scopedFiles,
    // 面板打开期间跟随正文刷新周期（隐藏时 refreshTick 本身停拍，零增量请求）。
    fileRefreshTick,
  ]);

  // 子 agent 全量名单拉取（观察台 §二，state 见上方 subagentList）：挂载 +
  // subagentTick 变化时重拉。subagentTick = refreshTick（10s 轮询 + 手动刷新
  // 免费继承 hidden 暂停/恢复补刷），但 **finished 冻结为 0**（评审 P2-1：清单要
  // 历史回溯 §二.6，而 finished 后磁盘数据不再变化——不再随 refreshTick 轮询；
  // processing→finished 翻转时 tick N→0 恰好触发最后一次重拉刷新名单终态，之后
  // 停拍；chip 的 finished 挂载门仍在 cardDock）
  useEffect(() => {
    if (windowScoped) return;
    let alive = true;
    fetchSessionSubagents(session.agentType, session.id, session.dshInstanceId)
      .then((v) => {
        if (!alive) return;
        setSubagentList(v);
        setSubagentLoadedFor(`${session.agentType}:${session.id}`);
      })
      .catch(() => {
        /* 静默：保留上一份；首拉失败维持 null */
      });
    return () => {
      alive = false;
    };
  }, [session.agentType, session.id, session.dshInstanceId, subagentTick, windowScoped]);

  // H11：打开 DSH 控制台。
  //
  // 语义要点（与 spec §4/N06 对齐）：
  // * 入口 URL 是**相对能力路径**，由浏览器按当前渠道 origin 解析；
  // * `window.open` 只开新上下文，当前页不导航、不改 URL、不丢滚动与草稿；
  // * 控制台自身跑在 opaque sandbox 里，拿不到兔维斯的设备权限；
  // * 被拦截或入口不可用时如实报错，绝不静默失败。
  //
  // T3（spec §5.1）：弹窗被拦截时仍完成签发+兑换，并给出可点击的
  // 「在新页面打开」兜底链接（target=_blank + noopener——链接点击是新的用户
  // 手势，不会再被拦截；原页不导航、草稿与阅读位置保留）。入口/兑换失败按
  // 安全错误码映射可操作文案（设备授权过期 / 实例不可用 / 网页凭据未就绪 /
  // 换代失效分开呈现），不折叠成一句通用失败。
  const openConsole = useCallback(async () => {
    if (consoleOpening) return;
    setConsoleOpening(true);
    setConsoleError(null);
    setConsoleFallback(null);
    // 同步开空白页：必须发生在用户手势内，否则浏览器按弹窗拦截。
    // 不能传 `noopener`——带 noopener 时 `window.open` 恒返回 null，
    // 用它判断「是否被拦截」会把成功打开误报成拦截。因此先开 about:blank，
    // 拿到句柄后再 `opener = null` 断链并导航到能力路径。
    const opened = window.open("about:blank", "_blank");
    // 断链必须**同步**完成（签发/兑换的网络等待之前）——about:blank 继承本页
    // origin，句柄不能在等待期间带着 opener 悬置。
    if (opened !== null) opened.opener = null;
    try {
      const entry = await fetchConsoleEntry(session.id, session.dshInstanceId);
      if (opened === null) {
        // 弹窗被拦截：不导航原页；签发/兑换已就绪 → 兜底链接接手。
        setConsoleError(i18n.t("mobile.console.popupBlocked"));
        setConsoleFallback(entry.url);
        return;
      }
      opened.location.replace(entry.url);
    } catch (e) {
      // 入口不可用：关掉刚开的空白页，不留空白标签，也不假装已打开。
      opened?.close();
      const err = e instanceof ApiError ? e : null;
      const code = typeof err?.data?.error === "string" ? err.data.error : null;
      setConsoleError(consoleEntryErrorCopy(code));
    } finally {
      setConsoleOpening(false);
    }
  }, [consoleOpening, session.id, session.dshInstanceId]);

  // 链接化 Set（派生自面板条目，单一数据源）：正文路径匹配用
  const files = useMemo(() => new Set(fileEntries.map((e) => e.path)), [fileEntries]);
  /** 子 agent id 名单（预览目标校验用；与列表渲染同一份数据） */
  const subagentIds = useMemo(() => (subagentList ?? []).map((s) => s.id), [subagentList]);
  /** 本会话稳定身份（文件成功标记/子 agent 成功标记用同一口径） */
  const currentSessionIdentity = `${session.agentType}:${session.id}`;

  // ===== T05：会话级工作区状态写回 =====
  // 文件档位 / 分隔比例：局部 state 保留即时交互，任何变化写回会话工作区
  // （同值写回由 store 去重，不引发重渲染）
  useEffect(() => {
    updateWorkspace({ fileScope });
  }, [fileScope, updateWorkspace]);
  useEffect(() => {
    updateWorkspace({ fileRatioV });
  }, [fileRatioV, updateWorkspace]);
  useEffect(() => {
    updateWorkspace({ fileRatioH });
  }, [fileRatioH, updateWorkspace]);
  // 预览目标：每次开/关/切 sheet/换布局都写回（含 preview=null 的「主动关闭」；
  // previewInitialized 由 previewTouchedRef 决定——默认布局不算用户选择，
  // 返回会话时按当前方向重新给默认；用户动作过则固定保留当前开合）
  useEffect(() => {
    updateWorkspace({ preview, previewInitialized: previewTouchedRef.current });
  }, [preview, updateWorkspace]);
  // 预览目标有效性（T05）：文件/子 agent 名单**本会话成功落地**后校验存下来的
  // 目标；目标已消失 → 退回文件列表并显示可见原因（绝不继续指向不存在的对象）。
  // 失败/旧会话载荷不参与校验（filesLoadedFor / subagentLoadedFor 双门）。
  // 文件目标只在 backToList=true（来源=文件列表）时校验：消息正文/计划文件直达的
  // 目标（backToList=false）可能本来就不在 /session-files 表里，不能用表判死。
  // 子 agent 目标始终校验（id 来自权威名单）。
  useEffect(() => {
    if (!previewValidationPendingRef.current) return;
    if (preview === null || preview.open.kind === "none") return;
    if (preview.open.kind === "file") {
      if (!preview.backToList) {
        previewValidationPendingRef.current = false;
        return;
      }
      if (
        !fileResultCurrent ||
        !fileOwnerCurrent ||
        filesLoadedFor !== `${currentSessionIdentity}|${fileScope}`
      )
        return;
    } else if (subagentLoadedFor !== currentSessionIdentity || subagentList === null) {
      return;
    }
    const result = validatePreview(preview, files, subagentIds);
    // 校验完成（有效或失效）即结束本会话的恢复校验；后续用户动作不再进入此门
    previewValidationPendingRef.current = false;
    if (result.stale) {
      // 回退是明确的状态变化：固定到会话上（下次返回仍显示文件列表 + 原因）
      previewTouchedRef.current = true;
      setPreview(result.preview);
      setPreviewStale(true);
    }
  }, [
    preview,
    files,
    subagentIds,
    filesLoadedFor,
    fileResultCurrent,
    fileOwnerCurrent,
    subagentLoadedFor,
    currentSessionIdentity,
    fileScope,
    subagentList,
  ]);
  // 换会话（或换工作区 key）时清掉上一会话的失效提示
  useEffect(() => {
    setPreviewStale(false);
  }, [activeWorkspaceKey]);

  // ===== T06：工作区外壳下的丙呈现 =====
  /** 外壳内乙丙恒为左右并排（UI-2 起取消上下排布），预览 mode 固定 split-h；
   *  standalone 路径为 null，不干预既有三态切换器。 */
  const shellPreviewMode: PreviewMode | null = presentation === undefined ? null : "split-h";

  /** 丙首次可见 / 重新可见时显示当前会话的文件列表（spec §1.1、§1.3）。
   *  这个默认展开不算用户选择（previewTouchedRef 保持原值）：离开会话后仍按方向
   *  默认；只有用户主动开/关/切目标才把开合固定到会话上。 */
  useEffect(() => {
    if (presentation === undefined || !presentation.detail) return;
    if (preview !== null) return;
    setPreview({
      sheet: "files",
      open: { kind: "none" },
      mode: shellPreviewMode ?? "split-h",
      backToList: false,
      openSeq: 0,
    });
  }, [presentation, preview, shellPreviewMode]);

  /** 外壳排列/全屏变化时同步预览 mode：布局由 App 决定，mode 只作同源派生，
   *  保证 FilePreview 的 data-mode 与布局控件/乙丙上下不出现矛盾状态。 */
  useEffect(() => {
    if (shellPreviewMode === null) return;
    setPreview((p) =>
      p !== null && p.mode !== shellPreviewMode ? { ...p, mode: shellPreviewMode } : p
    );
  }, [shellPreviewMode]);

  // T13：通用消息身份 = 跨页稳定键（内容指纹 + 尾部出现序号），折叠覆盖与翻页
  // 锚点都用它；`seq` 会随 limit 重排，不能当身份。
  const messageKeys = useMemo(
    () =>
      stableMessageKeys(
        (messages ?? []).map((message) => ({
          role: message.role ?? "",
          kind: message.kind,
          ts: message.ts ?? null,
          content: message.content ?? "",
          toolName: message.toolName ?? null,
          toolArgs: message.toolArgs ?? null,
        }))
      ),
    [messages]
  );
  const messageKeyByObject = useMemo(() => {
    const map = new Map<SessionMessage, string>();
    (messages ?? []).forEach((message, index) => {
      const key = messageKeys[index];
      if (key !== undefined) map.set(message, key);
    });
    return map;
  }, [messages, messageKeys]);
  const messageKeyOf = useCallback(
    (m: SessionMessage): string => messageKeyByObject.get(m) ?? `seq:${m.seq}`,
    [messageKeyByObject]
  );

  const isCollapsed = useCallback(
    (m: SessionMessage, key: string): boolean => {
      const forced = expandedOverride.get(key);
      if (forced !== undefined) return forced; // 手动展开/再折叠优先
      // 过程一键折叠模式位（2026-10-04）：开着时过程消息一律收起——含折叠后
      // 新到达的条目（wire 默认 tool-result 展开，缺这层「过程折叠」永远够不到
      // 它们，按钮在运行态是 no-op，见 collapseAll 注释）
      if (processAllCollapsed && isProcessFoldable(m)) return true;
      // T1：plan 一等卡片恒展开——运行态与总结态都不折叠（豁免总结模式折叠）
      // T7：plan-file 计划文件卡同为入口卡，恒展开（与 plan 同款豁免）
      if (m.kind === "plan" || m.kind === "plan-file") return false;
      if (isSummary) {
        // 总结模式只折**明确的过程类别**；user/assistant 正文与最终答复一律直显
        // （不再用「是否最后一条 assistant」猜终稿——那会把实际答复藏起来）。
        return isProcessFoldable(m);
      }
      // 运行中：保持 wire collapsed 字段语义（thinking / tool-call 恒折叠）
      return m.collapsed;
    },
    [expandedOverride, processAllCollapsed, isSummary]
  );

  const toggleCollapsed = useCallback(
    (m: SessionMessage, key: string) => {
      setExpandedOverride((prev) => {
        const next = new Map(prev);
        next.set(key, !isCollapsed(m, key));
        return next;
      });
    },
    [isCollapsed]
  );

  /** 宽屏判定（matchMedia 防御式访问；jsdom / 隐私模式可能缺失，theme.ts 同款口径）。
   *  **仅作竖屏下「点文件默认布局」的回退口径**（2026-10-27 用户裁决 U5：竖屏手动点文件
   *  的默认布局不改）——方向判定本身一律走 viewportKind（纯宽高比），不看这个阈值 */
  const isWideViewport = useCallback((): boolean => {
    try {
      return window.matchMedia?.("(min-width: 768px)")?.matches ?? false;
    } catch {
      return false; // matchMedia 缺失/异常 → 窄屏语义（Task 8 原裁决）
    }
  }, []);

  /** 打开预览时的默认布局：横屏恒 split-h（U3 的延伸——横屏点文件不该掉回全屏浮层）；
   *  竖屏沿用既有 ≥768px 口径（U5 明确不改），与旋转默认互不干扰 */
  const defaultPreviewMode = useCallback(
    (): PreviewMode =>
      viewportKind === "landscape" || isWideViewport() ? "split-h" : "fullscreen",
    [viewportKind, isWideViewport]
  );

  // 点文件链接（消息正文）→ 预览。Bug 2 顺手项（spec P9「按屏幕宽度自适应」）：
  // ≥768px 分屏（2026-09-20 裁决 + T2 决策 2 收口：宽屏默认 split-h = 左对话右文件）、
  const previewStagedAttachment = useCallback(
    (path: string, stagedAttachmentId?: string) => {
      previewTouchedRef.current = true;
      onRequestDetail?.();
      const pairingEpoch = currentPairingEpoch();
      setPreview((p) => ({
        sheet: "files",
        open: { kind: "file", path, stagedAttachmentId },
        mode: p?.mode ?? "fullscreen",
        backToList: false,
        address: null,
        openFrom: "message",
        fileOwner,
        pairingEpoch,
        openSeq: (p?.openSeq ?? 0) + 1,
      }));
    },
    [onRequestDetail, setPreview, fileOwner]
  );

  // <768px 全屏；手动切换随时覆盖该默认值。2026-10-27 起横屏恒 split-h（见 defaultPreviewMode）。
  // 正文进入 → files sheet 选中该文件，backToList=false（无返回列表按钮，既有行为不变）
  const openFile = useCallback(
    (path: string, fragment?: string, address?: ArtifactAddress | null) => {
      if (fileUnavailable || (scopedFiles && !files.has(path))) return;
      previewTriggerRef.current =
        document.activeElement instanceof HTMLElement ? document.activeElement : null;
      const reported =
        address ??
        (reportedArtifactAddressRef.current?.path === path
          ? reportedArtifactAddressRef.current
          : null);
      reportedArtifactAddressRef.current = null;
      // C13/T09：捕获完整地址（含 messageId / nodeIdentity）；调用方只给 fragment
      // 时按当前目标补齐。
      const captured: ArtifactAddress | null =
        reported ??
        (fragment
          ? {
              sessionId: session.id,
              agentType: session.agentType,
              hostId: expectedHostId,
              path,
              fragment,
            }
          : null);
      const pairingEpoch = currentPairingEpoch();
      setPreviewStale(false);
      previewValidationPendingRef.current = false;
      previewTouchedRef.current = true;
      // T06：外壳模式下确保丙可见（乙/甲布局点正文文件链接也要能打开详情）
      onRequestDetail?.();
      setPreview((p) => ({
        sheet: "files",
        open: { kind: "file", path },
        mode: defaultPreviewMode(),
        backToList: false,
        address: captured,
        openFrom: "message",
        fileOwner,
        pairingEpoch,
        // 每次显式打开都推进刷新键（同一路径再点一次也重读当前内容）
        openSeq: (p?.openSeq ?? 0) + 1,
      }));
    },
    [
      expectedHostId,
      fileOwner,
      fileUnavailable,
      scopedFiles,
      files,
      session.id,
      session.agentType,
      defaultPreviewMode,
      onRequestDetail,
      setPreviewStale,
    ]
  );

  // 从文件看板进入单文件预览（M3+）：backToList=true → 预览页头显示返回按钮；
  // 布局沿用当前 mode（往返保持，用户裁决「布局保持」）
  const openFileFromList = useCallback(
    (path: string) => {
      if (fileUnavailable || (scopedFiles && !files.has(path))) return;
      // 从看板打开的是文件本身（不是某条消息的引用）：清空地址，反查按路径走。
      const pairingEpoch = currentPairingEpoch();
      setPreviewStale(false);
      previewValidationPendingRef.current = false;
      previewTouchedRef.current = true;
      onRequestDetail?.();
      setPreview((p) => ({
        sheet: "files",
        open: { kind: "file", path },
        mode: p?.mode ?? "fullscreen",
        backToList: true,
        address: null,
        openFrom: "tree",
        fileOwner,
        pairingEpoch,
        openSeq: (p?.openSeq ?? 0) + 1,
      }));
    },
    [onRequestDetail, setPreviewStale, fileOwner, fileUnavailable, scopedFiles, files]
  );

  const openDshMedia = (item: DshMediaReference, backToList = false) => {
    setPreviewStale(false);
    previewValidationPendingRef.current = false;
    previewTouchedRef.current = true;
    onRequestDetail?.();
    const pairingEpoch = currentPairingEpoch();
    setPreview((previous) => ({
      sheet: "files",
      open: { kind: "file", path: item.name, mediaRefId: item.refId },
      pairingEpoch,
      address: null,
      mode: (backToList ? previous?.mode : undefined) ?? defaultPreviewMode(),
      backToList,
      openSeq: (previous?.openSeq ?? 0) + 1,
    }));
  };

  // chip 直达子 agent 详情（观察台 §二.4）：切到 subagents sheet 并选中该 agent。
  // 2026-10-09 sheet 两层级导航裁决：子 Agent sheet 不做预览区内分屏，清单与详情
  // 是两级导航——chip 直达落在详情级，backToList=true（页头返回钮回清单，与清单
  // 点卡同款，避免死端）；mode 仍按宽窄屏赋值（文件 sheet 消费；子 Agent sheet
  // 忽略 mode 恒单栏）
  const openSubagent = useCallback(
    (id: string) => {
      setPreviewStale(false);
      previewValidationPendingRef.current = false;
      previewTouchedRef.current = true;
      onRequestDetail?.();
      setPreview((p) => ({
        sheet: "subagents",
        open: { kind: "subagent", id },
        mode: defaultPreviewMode(),
        backToList: true,
        openSeq: p?.openSeq ?? 0,
      }));
    },
    [defaultPreviewMode, onRequestDetail, setPreviewStale]
  );

  // 清单看板点卡进入（观察台 §二.5）：沿用当前 mode（往返保持，openFileFromList 同款）
  const openSubagentFromList = useCallback(
    (id: string) => {
      setPreviewStale(false);
      previewValidationPendingRef.current = false;
      previewTouchedRef.current = true;
      onRequestDetail?.();
      setPreview((p) => ({
        sheet: "subagents",
        open: { kind: "subagent", id },
        mode: p?.mode ?? "fullscreen",
        backToList: true,
        openSeq: p?.openSeq ?? 0,
      }));
    },
    [onRequestDetail, setPreviewStale]
  );

  // 顶栏 sheet 钮切换（T1 sheet 化）：两看板平级互切；跨 sheet 的选中态不携带
  // （file 选中在 subagents sheet 无从显示，反之亦然）→ 一并收回看板态
  const switchSheet = useCallback(
    (sheet: "files" | "subagents") => {
      setPreviewStale(false);
      previewValidationPendingRef.current = false;
      previewTouchedRef.current = true;
      setPreview((p) =>
        p === null || (p.sheet === sheet && fileOwnerCurrent)
          ? p
          : { ...p, sheet, open: { kind: "none" }, backToList: false }
      );
    },
    [setPreviewStale, fileOwnerCurrent]
  );

  // 页头面板入口（M3+）：默认布局见 defaultPreviewMode（横屏恒 split-h；竖屏沿用
  // ≥768px 口径）。2026-10-27 起横屏进详情时面板本就开着，此钮即「收起右栏」。
  // 面板开启态 = files sheet 看板态（页头按钮高亮依据；文件预览/子 agent 详情
  // 不算——那是从看板或正文进入的下一层）；再点收回（ZCode 式排版，2026-09-16 用户裁决）
  const panelOpen = preview !== null && preview.sheet === "files" && preview.open.kind === "none";
  const togglePanel = useCallback(() => {
    setPreviewStale(false);
    previewValidationPendingRef.current = false;
    previewTouchedRef.current = true;
    // T06：外壳模式下文件面板就是丙的开合入口——打开时展开丙，收起时收起丙
    if (panelOpen) {
      onHideDetail?.();
    } else {
      onRequestDetail?.();
    }
    setPreview((p) =>
      p !== null && p.sheet === "files" && p.open.kind === "none"
        ? null
        : {
            sheet: "files",
            open: { kind: "none" },
            mode: defaultPreviewMode(),
            backToList: false,
            openSeq: p?.openSeq ?? 0,
          }
    );
  }, [defaultPreviewMode, onHideDetail, onRequestDetail, panelOpen, setPreviewStale]);

  /** 关闭预览：独立路径 = 既有语义（仅关预览，对话原地）；
   *  外壳路径 = 关预览并收起丙（abc→ab、bc/c→乙）。全屏态的关闭钮走
   *  onExitFullscreen，不经过这里（保持阅读目标）。 */
  const closePreview = useCallback(() => {
    setPreviewStale(false);
    previewValidationPendingRef.current = false;
    previewTouchedRef.current = true;
    setPreview(null);
    onHideDetail?.();
    const trigger = previewTriggerRef.current;
    previewTriggerRef.current = null;
    requestAnimationFrame(() => {
      if (trigger?.isConnected) trigger.focus();
    });
  }, [onHideDetail, setPreviewStale]);

  /** 文件池入口（Task 6：fileChange chip 超限汇总行）：已开着文件面板则保持，
   *  否则切到文件面板（沿用当前布局口径；文件选中态收回一级看板）。 */
  const showFilePanel = useCallback(() => {
    setPreviewStale(false);
    previewValidationPendingRef.current = false;
    previewTouchedRef.current = true;
    onRequestDetail?.();
    setPreview((p) =>
      p !== null && p.sheet === "files" && p.open.kind === "none"
        ? p
        : {
            sheet: "files",
            open: { kind: "none" },
            mode: defaultPreviewMode(),
            backToList: false,
            openSeq: p?.openSeq ?? 0,
          }
    );
  }, [defaultPreviewMode, onRequestDetail, setPreviewStale]);

  // 从二级内容（文件预览 / 子 agent 详情）返回所在 sheet 的看板态（保持当前布局 mode）
  const backToBoard = useCallback(() => {
    previewValidationPendingRef.current = false;
    previewTouchedRef.current = true;
    setPreview((p) => (p ? { ...p, open: { kind: "none" }, backToList: false } : p));
  }, []);

  // 布局切换（顶栏 sheet bar 唯一实例，S5 裁决——预览组件内部的切换器已删）
  const changePreviewMode = useCallback((mode: PreviewMode) => {
    previewTouchedRef.current = true;
    setPreview((p) => (p ? { ...p, mode } : p));
  }, []);

  // ===== Task 7：定位动作接线（窄屏先切回消息区）与命中高亮 =====

  /** 摘除命中高亮属性并清掉两秒计时器（结束/换会话/新动作/卸载共用）。 */
  const clearJumpHighlight = useCallback(() => {
    if (jumpHighlightTimerRef.current !== null) {
      clearTimeout(jumpHighlightTimerRef.current);
      jumpHighlightTimerRef.current = null;
    }
    for (const el of jumpHighlightNodesRef.current) {
      el.removeAttribute("data-jump-hit");
      el.removeAttribute("data-jump-node");
    }
    jumpHighlightNodesRef.current = [];
  }, []);

  /** 发起一次定位（新点击 = 新动作）：窄屏（全屏浮层）先切回消息区并保留返回快照，
   *  宽屏分屏下预览保持原位。查找本身由 useArtifactJump 执行（当前页 + 最多四页）。 */
  const startArtifactJump = useCallback(
    (target: ArtifactJumpTarget) => {
      const current = preview;
      if (presentation !== undefined) {
        // T06 外壳：定位结果在乙（消息区）——乙被收起（单栏丙/全屏阅读）时先请外壳
        // 展开乙；预览目标保持不销毁（不再沿用窄屏「关预览再返回」的快照协议）。
        if (!presentation.conversation) onRequestConversation?.();
        setJumpReturnPreview(null);
      } else if (current?.mode === "fullscreen") {
        setJumpReturnPreview(current);
        previewValidationPendingRef.current = false;
        previewTouchedRef.current = true;
        setPreview(null);
      } else {
        setJumpReturnPreview(null);
      }
      clearJumpHighlight();
      void artifactJump.jump(target);
    },
    [presentation, onRequestConversation, preview, artifactJump, clearJumpHighlight]
  );

  /** 文件池来源按钮：按条目身份（fileKey 优先，未知来源退化 path）发起查找。 */
  const locateFromPanel = useCallback(
    (entry: FilePanelEntry) => {
      startArtifactJump({ fileKey: entry.fileKey ?? null, path: entry.path });
    },
    [startArtifactJump]
  );

  /** 预览页头定位：用当前打开路径解析身份；找不到条目时 fileKey 为 null（不预造
   *  messageId，也不猜别名），仍走同一有界查找。 */
  const previewPairingEpoch = preview?.pairingEpoch;
  const [nativeLocate, setNativeLocate] = useState<{
    owner: string;
    address: ArtifactAddress;
  } | null>(null);
  const [nativeLocateMiss, setNativeLocateMiss] = useState(false);
  // 逐窗反查只认同次点击的正式消息与实际链接节点，不用 seq、旧历史或同名消息代替。
  useLayoutEffect(() => {
    if (!scopedFiles) return;
    setNativeLocateMiss(false);
    clearJumpHighlight();
  }, [fileOwner, scopedFiles, fileUnavailable, preview, clearJumpHighlight]);
  useLayoutEffect(() => {
    if (!nativeLocate) return;
    setNativeLocate(null);
    if (fileUnavailable || nativeLocate.owner !== fileOwner) return;
    const { address } = nativeLocate;
    const match = nativeFileNode(messageAreaRef.current, address);
    if (!match) {
      setNativeLocateMiss(true);
      return;
    }
    const { row, node } = match;
    row.dataset.jumpHit = "true";
    node.dataset.jumpNode = "true";
    jumpHighlightNodesRef.current = [row, node];
    node.scrollIntoView?.({ block: "center" });
    jumpHighlightTimerRef.current = setTimeout(clearJumpHighlight, ARTIFACT_JUMP_HIGHLIGHT_MS);
  }, [nativeLocate, fileUnavailable, fileOwner, clearJumpHighlight]);
  const locateFileInMessages = useCallback(
    (path: string, address?: ArtifactAddress | null) => {
      const host = currentConfirmedHostId().trim();
      if (previewPairingEpoch !== undefined && !isPairingEpochCurrent(previewPairingEpoch)) return;
      if (expectedHostId && host !== expectedHostId.trim()) return;
      if (
        address &&
        (address.sessionId !== session.id ||
          address.agentType !== session.agentType ||
          address.path !== path ||
          (address.hostId && address.hostId.trim() !== host))
      )
        return;
      if (scopedFiles) {
        if (!fileOwnerCurrent || !fileOwner || !address) {
          setNativeLocateMiss(true);
          return;
        }
        let target = address;
        if (!address.messageId?.trim()) {
          if (preview?.openFrom !== "tree") {
            setNativeLocateMiss(true);
            return;
          }
          const candidates = [
            ...(messageAreaRef.current?.querySelectorAll<HTMLElement>(
              "[data-native-seq] button[data-file-path]"
            ) ?? []),
          ].filter((node) => node.dataset.filePath === path);
          const id =
            candidates.length === 1
              ? candidates[0].closest<HTMLElement>("[data-native-id]")?.dataset.nativeId
              : undefined;
          if (!id?.trim()) {
            setNativeLocateMiss(true);
            return;
          }
          target = { ...address, messageId: id, fragment: candidates[0].dataset.fileFragment };
        }
        // 单栏先在仍挂载的正文核实链接，避免切栏后把失败提示藏在预览中。
        if (!nativeFileNode(messageAreaRef.current, target)) {
          setNativeLocateMiss(true);
          return;
        }
        if (presentation && !presentation.conversation) onRequestConversation?.();
        if (!presentation && preview?.mode === "fullscreen") {
          setJumpReturnPreview(preview);
          setPreview(null);
        }
        clearJumpHighlight();
        setNativeLocate({ owner: fileOwner, address: target });
        return;
      }
      const matched = fileView.find((entry) => entry.path === path);
      // 从附件卡直达预览时，打开的可能是附件的展示原文（与后端展示路径不同形态）：
      // 只用**同一 path** 的结构化附件身份键补足，不猜别名。
      const fromArtifact =
        fileReferenceRange
          .flatMap((message) => message.artifacts ?? [])
          .find((artifact) => artifact.path === path)?.fileKey ?? null;
      // C13：地址里带了原消息 id 时，定位只在该消息内匹配——同路径多引用不再串。
      // T09：目标映射只此一处（文件表身份由本层补，地址字段不再手抄）；
      // 无地址（从看板直接打开）时按当前已证目标合成一个纯路径地址。
      const targetAddress: ArtifactAddress =
        address ??
        ({
          sessionId: session.id,
          agentType: session.agentType,
          hostId: expectedHostId,
          path,
        } as ArtifactAddress);
      startArtifactJump(artifactJumpTargetOf(targetAddress, matched?.fileKey ?? fromArtifact));
    },
    [
      fileView,
      fileReferenceRange,
      startArtifactJump,
      session.id,
      session.agentType,
      expectedHostId,
      previewPairingEpoch,
      scopedFiles,
      fileOwnerCurrent,
      fileOwner,
      presentation,
      onRequestConversation,
      preview,
      clearJumpHighlight,
    ]
  );

  /** 返回定位前被关闭的全屏预览（失败/结束后仍能回到原文件预览）。 */
  const returnToJumpPreview = useCallback(() => {
    if (jumpReturnPreview === null) return;
    previewTouchedRef.current = true;
    setPreview(jumpReturnPreview);
    setJumpReturnPreview(null);
  }, [jumpReturnPreview]);

  /** 关闭定位提示（结束本次动作；高亮与返回快照一并清理）。 */
  const dismissJumpBanner = useCallback(() => {
    clearJumpHighlight();
    setJumpReturnPreview(null);
    artifactJump.reset();
  }, [artifactJump, clearJumpHighlight]);

  const { rejectMissingNode } = artifactJump;
  // 命中：先等目标 DOM（更早页合并是异步渲染），再滚动 + 高亮约两秒。
  // 新动作（phase 离开 hit）与卸载都会清掉上一次高亮，不留下悬挂计时器。
  useEffect(() => {
    const { phase, hit } = artifactJump.state;
    if (phase !== "hit" || hit === null) {
      clearJumpHighlight();
      return;
    }
    let cancelled = false;
    let raf: number | null = null;
    // C09：目标若在折叠过程段内，先揭示所属段/条目，等 DOM 出现再滚动+高亮。
    const revealToken = beginReveal({ messageId: hit.messageId });
    const deadline = Date.now() + ARTIFACT_JUMP_DOM_WAIT_MS;
    const attempt = () => {
      if (cancelled) return;
      const area = messageAreaRef.current;
      const matches: HTMLElement[] = [];
      if (area !== null) {
        // 同一消息 id 可能同时挂在**外层折叠段容器**与**正文项**上（C09 给
        // TurnActivityGroup 容器补了 data-message-id）：整条链路都标高亮，
        // 滚动/文件锚点取最深的正文项（不把外层壳当命中节点）。
        for (const el of area.querySelectorAll<HTMLElement>("[data-message-id]")) {
          if (el.getAttribute("data-message-id") === hit.messageId) matches.push(el);
        }
      }
      const messageEl = matches.length > 0 ? matches[matches.length - 1] : null;
      const node = messageEl === null ? null : jumpHitNode(messageEl, hit);
      if (node !== null) {
        for (const el of matches) el.setAttribute("data-jump-hit", "true");
        const marked = [...matches];
        if (node !== null && !marked.includes(node)) {
          node.setAttribute("data-jump-node", "true");
          marked.push(node);
        }
        jumpHighlightNodesRef.current = marked;
        if (typeof node.scrollIntoView === "function") {
          node.scrollIntoView({ block: "center" });
        }
        endReveal(revealToken);
        jumpHighlightTimerRef.current = setTimeout(() => {
          jumpHighlightTimerRef.current = null;
          clearJumpHighlight();
        }, ARTIFACT_JUMP_HIGHLIGHT_MS);
        return;
      }
      if (Date.now() >= deadline) {
        endReveal(revealToken);
        rejectMissingNode(hit);
        return;
      }
      raf = requestAnimationFrame(attempt);
    };
    attempt();
    return () => {
      cancelled = true;
      if (raf !== null) cancelAnimationFrame(raf);
      endReveal(revealToken);
    };
  }, [artifactJump.state, rejectMissingNode, clearJumpHighlight, beginReveal, endReveal]);

  // 卸载清理高亮计时器；换会话清理高亮与返回快照
  useEffect(() => () => clearJumpHighlight(), [clearJumpHighlight]);
  useEffect(() => {
    clearJumpHighlight();
    setJumpReturnPreview(null);
  }, [session.id, clearJumpHighlight]);

  // 方向 / 分辨率变化（2026-10-27 用户裁决 U4：变化时检查一次，回到该方向默认；
  // 2026-10-28 U7 追加例外：**全屏阅读文件时一律维持全屏**）。
  // **只依赖 viewportKind**——若把 preview 读进 effect 或写进 deps，每次布局变动都会
  // 重跑：横屏手切全屏被立刻拽回 split-h、竖屏手动打开预览被立刻关掉，切换器与页头
  // 📁 钮全哑。故用函数式 updater 读旧值、用 prevKindRef 判首次（不用布尔门闩：
  // StrictMode 双挂载会多跑一次重置）。
  // 两向都清返回快照：竖屏「定位」留下的 fullscreen 快照若跨旋转存活，横屏点「返回
  // 文件预览」会在横屏弹出竖屏时代的全屏浮层。清快照必须写在 updater 之外（updater
  // 须是纯函数，StrictMode 下可能执行两次）。
  const prevKindRef = useRef(viewportKind);
  useEffect(() => {
    // T06：工作区外壳下栏位由 App 的档位/组合决定——方向变化不再自行开合预览
    // （否则窄屏切 b 时会把丙的阅读目标清掉，违反「缩窄隐藏、放宽恢复」）。
    if (presentation !== undefined) return;
    if (prevKindRef.current === viewportKind) return;
    prevKindRef.current = viewportKind;
    setJumpReturnPreview(null);
    setPreview((p) => {
      // 例外（U7）：当前处于全屏阅读态时原样维持。判据是**此刻的状态**（mode），
      // 不是「用户是否手动切过全屏」——竖屏窄屏点文件默认就是全屏，此刻同样算
      // 「正在全屏阅读」，旋转一并豁免。左右分屏 / 上下分屏则照常按方向重排。
      if (p?.mode === "fullscreen") return p;
      if (viewportKind === "landscape") {
        // 竖→横：聊天框状态下打开右栏看板；已有预览则保留内容、只改布局
        return p === null ? defaultPreviewFor("landscape") : { ...p, mode: "split-h" };
      }
      return null; // 横→竖：回聊天框（U4 直译：不保留预览）
    });
  }, [presentation, viewportKind]);

  // 消息渲染器（观察台 T6 起迁至 ./message-render 共用）：renderBody 消费本页
  // 既有 openFile（正文路径点击 → 预览）与 files（链接化路径集）
  /** T09：正文点击先上报完整地址（含 messageId/nodeIndex/fragment）；紧随其后的
   *  openFile 认领它并写入 previewAddress，反查据此精确回到原节点。 */
  const handleArtifactReference = useCallback((address: ArtifactAddress) => {
    reportedArtifactAddressRef.current = address;
  }, []);

  const { renderBody, renderMarkdown, renderLinkifiedText } = useMessageRenderers({
    openFile,
    files,
    projectPath: scopedFiles ? currentNative?.directory : session.projectPath,
    windowEntries: scopedFiles ? fileEntries : undefined,
    listedFilesOnly: scopedFiles,
    // C13：正文链接的地址身份（sessionId/agentType/hostId）在渲染时冻结，
    // 点击产出的 ArtifactAddress 随 openFile 第三参带回，反查据此精确定位。
    artifactIdentity: {
      sessionId: session.id,
      agentType: session.agentType,
      hostId: expectedHostId,
    },
    onArtifactReference: handleArtifactReference,
  });
  /** T09：通用正文与整条复制共用共享渲染器；稳定消息身份同时供反查和 Markdown 链接使用。 */
  const renderGenericBody = (m: SessionMessage, messageId: string) => renderBody(m, messageId);

  const retry = useCallback(() => {
    setError(null);
    // P2-B：手动刷新（页头刷新按钮 / 错误重试）无条件落底，保留既有行为
    pollFollowRef.current = true;
    setRefreshTick((t) => t + 1);
    if (session.agentType === "dsh") bumpSendInfo();
  }, [session.agentType, bumpSendInfo]);

  const nativeWindowRefresh = useRef<(() => void) | null>(null);
  // UI-3 Blocker：手动刷新必须读**当前可见正文的来源**。
  // - Codex App 原生线程：可见正文是 native 投影，刷新只能走 `codex.refresh()`
  //   （GET /codex/thread）；再 bump 通用 refreshTick 只会重读被投影取代的
  //   /session-messages —— 线程 GET 不增加，用户看不到新正文。
  // - OpenCode 逐窗：只在用户点击时重读当前面板的 /opencode/view；
  //   通用 refreshTick 仍刷新已打开的文件面板，不驱动原窗读取。
  // - 通用会话：可见正文是 /session-messages，沿用既有 poll 重拉链路。
  const manualRefresh = useCallback(() => {
    if (codexProjectionActive) {
      void refreshCodex();
      return;
    }
    nativeWindowRefresh.current?.();
    retry();
  }, [codexProjectionActive, refreshCodex, retry]);

  // C11：工作区顶栏「刷新对话」→ 与页头刷新同一动作（首渲染不触发）。
  const lastRefreshSignalRef = useRef(refreshSignal);
  useEffect(() => {
    if (refreshSignal === undefined) return;
    if (lastRefreshSignalRef.current === refreshSignal) return;
    lastRefreshSignalRef.current = refreshSignal;
    manualRefresh();
  }, [manualRefresh, refreshSignal]);

  // ---- R5 一键 resume（在电脑上打开，Task 11）----
  // 2026-09-20 归档区裁决 2（spec 2026-09-20-mobile-archive-history，验收 E-6）：
  // 活会话详情页不再提供「在电脑上打开」——resume 能力归 ArchiveDetail（历史页
  // 「在桌面端打开」），可用性门与错误文案在 ./resume-gate.ts 共享。

  // ---- 书签（M3+，2026-09-16 用户裁决）----
  // 恢复：拿到 兔维斯 进程 bootId 后从 localStorage 种回内存单例（刷新页面/
  // 卸载重挂均走此路径）；bootId 不一致（兔维斯 已重启）由 restore 内部清空
  useEffect(() => {
    let alive = true;
    void ensureBootId().then((boot) => {
      if (!alive || boot === null) return;
      restoreBookmarks(boot);
      setBookmarks(listBookmarks(bookmarkSessionKey));
    });
    return () => {
      alive = false;
    };
  }, [bookmarkSessionKey]);

  // 取锚：当前视口顶部可见的那条消息。消息 li 挂 data-seq，取第一个
  // 「底边越过容器顶边」的条目即视口首条
  const topVisibleMessage = useCallback((): { message: SessionMessage; anchor: string } | null => {
    const el = messageAreaRef.current;
    if (!el) return null;
    const areaTop = el.getBoundingClientRect().top;
    if (nativeConversation && currentNative) {
      for (const row of el.querySelectorAll<HTMLElement>("[data-native-id]")) {
        if (row.getBoundingClientRect().bottom <= areaTop) continue;
        const message = currentNative.messages.find((m) => m.seq === Number(row.dataset.nativeSeq));
        if (message && row.dataset.nativeId)
          return { message, anchor: `opencode:${row.dataset.nativeId}` };
      }
      return null;
    }
    const items = el.querySelectorAll<HTMLElement>("[data-seq]");
    for (const it of items) {
      if (it.getBoundingClientRect().bottom > areaTop) {
        const seq = Number(it.dataset.seq);
        const message = messages?.find((m) => m.seq === seq);
        return message ? { message, anchor: messageAnchor(message) } : null;
      }
    }
    return null;
  }, [messages, currentNative, nativeConversation]);

  const handleAddBookmark = useCallback(
    (color: string) => {
      const found = topVisibleMessage();
      if (found === null) {
        setBookmarkJumpMiss(true);
        return;
      }
      const { message: m, anchor } = found;
      addBookmark(bookmarkSessionKey, {
        color,
        seq: m.seq,
        anchor,
        preview: bookmarkPreview(m.content),
      });
      setBookmarks(listBookmarks(bookmarkSessionKey));
      setBookmarkJumpMiss(false);
    },
    [bookmarkSessionKey, topVisibleMessage]
  );

  const handleRemoveBookmark = useCallback(
    (color: string) => {
      removeBookmark(bookmarkSessionKey, color);
      setBookmarks(listBookmarks(bookmarkSessionKey));
    },
    [bookmarkSessionKey]
  );

  const handleClearBookmarks = useCallback(() => {
    clearBookmarks(bookmarkSessionKey);
    setBookmarks([]);
  }, [bookmarkSessionKey]);

  // 跳转：按指纹在当前窗口查回消息 → seq → 落到**实际正文节点**。
  // C09：`[data-seq]` 壳存在不代表正文挂载（折叠过程消息只有切换头）——目标若被
  // 折叠，先展开（setExpandedOverride），再等正文节点（`data-msg-body`）出现后滚动；
  // 等待有帧数上限，超时如实报 miss（不把壳当命中）。迟到的等待在切会话后自行放弃，
  // 不抢新会话的滚动位置。
  // 查不到（书签指向更早的未加载消息）→ **自动逐级「加载更早」**直到命中或到顶
  // （M5 P3-c：刷新后窗口只剩尾部 200 条，书签目标在更早分页——旧实现只提示手动
  // 加载，跳转等于失效）；到顶仍未命中 → miss 横幅
  const pendingJumpRef = useRef<{
    identity: string;
    anchor: string;
    nextLimit: number;
    minReadSerial: number;
  } | null>(null);
  const [jumpLoading, setJumpLoading] = useState(false);

  const scrollAnchorIntoView = useCallback(
    (anchor: string): boolean => {
      if (anchor.startsWith("opencode:")) {
        const row = Array.from(
          messageAreaRef.current?.querySelectorAll<HTMLElement>("[data-native-id]") ?? []
        ).find((el) => `opencode:${el.dataset.nativeId}` === anchor);
        if (!row) return false;
        row.scrollIntoView({ block: "start" });
        return true;
      }
      if (messages === null) return false;
      const target = messages.find((m) => messageAnchor(m) === anchor);
      if (!target) return false;
      const seq = target.seq;
      const stableKey = messageKeyOf(target);
      // 折叠判定与渲染同源（isToggleable / isCollapsed 的判据；此处内联是因为
      // isToggleable 的定义在下方，不能在 deps 里引用尚在 TDZ 的绑定）
      const toggleable = isProcessFoldable(target);
      const collapsed = toggleable && isCollapsed(target, stableKey);
      const selector = `[data-seq="${seq}"]`;
      /** 真实正文节点：折叠条目由 `data-msg-body` 标记（仅展开时挂载）；不可
       *  折叠消息正文恒随壳渲染，壳本身即正文宿主。 */
      const findBody = (): HTMLElement | null => {
        const li = messageAreaRef.current?.querySelector<HTMLElement>(selector) ?? null;
        if (li === null) return null;
        const body = li.querySelector<HTMLElement>(`[data-msg-body="${seq}"]`);
        if (body !== null) return body;
        return toggleable ? null : li;
      };
      // 先揭示所需折叠（只增不减：已展开保持展开），再等正文挂载
      if (collapsed) {
        setExpandedOverride((prev) => {
          if (prev.get(stableKey) === false) return prev;
          const next = new Map(prev);
          next.set(stableKey, false); // isCollapsed 语义：false = 强制展开
          return next;
        });
      }
      const immediate = findBody();
      if (immediate !== null) {
        immediate.scrollIntoView({ block: "start" });
        return true;
      }
      // 正文尚未挂载：揭示后等 React 提交（帧上限内），出现即滚到真实目标；
      // 超时或会话已切换 → 不滚、不报成功（超时置 miss 横幅，切会话静默放弃）
      const sid = session.id;
      const token = beginReveal({ seq });
      let framesLeft = SCROLL_REVEAL_MAX_FRAMES;
      const attempt = () => {
        if (sessionIdRef.current !== sid) {
          endReveal(token);
          return;
        }
        const el = findBody();
        if (el !== null) {
          el.scrollIntoView({ block: "start" });
          endReveal(token);
          return;
        }
        if (framesLeft <= 0) {
          endReveal(token);
          // 揭示超时 = 正文始终未挂载：如实报「定位失败」（不是「已到最早」）
          setBookmarkJumpFailed(true);
          return;
        }
        framesLeft -= 1;
        requestAnimationFrame(attempt);
      };
      requestAnimationFrame(attempt);
      return true;
    },
    [messages, isCollapsed, messageKeyOf, beginReveal, endReveal, session.id]
  );

  const pendingSourceJump = useRef<string | null>(null);
  const handleJumpBookmark = useCallback(
    (anchor: string) => {
      // 用户的新选择替代旧扩窗，即使新书签当场可见也不留旧续体。
      pendingJumpRef.current = null;
      pendingSourceJump.current = null;
      setJumpLoading(false);
      setBookmarkJumpMiss(false);
      setBookmarkJumpFailed(false);
      const nativeAnchor = anchor.startsWith("opencode:");
      if (nativeRoute && nativeAnchor !== nativeConversation) {
        pendingSourceJump.current = anchor;
        pollFollowRef.current = false;
        setShowNativeHistory(!nativeAnchor);
        return;
      }
      if (scrollAnchorIntoView(anchor)) {
        return;
      }
      if (nativeAnchor) {
        setBookmarkJumpMiss(true);
        return;
      }
      // 目标不在当前窗口：能扩则登记自动扩窗（逐级 200，至多 1000），否则 miss。
      // 等对应页真实落地才续查。首屏或手动扩窗已在途时，先等当前请求而不跳过它。
      const currentPageMissing =
        committedMessages === null || committedMessages.requestedLimit < limit;
      if (currentPageMissing || limit < MAX_LIMIT) {
        const nextLimit = currentPageMissing ? limit : Math.min(limit + PAGE_LIMIT, MAX_LIMIT);
        const active = activeMessageRead.current;
        const joinsActive =
          active?.identity === contentIdentity && active.requestedLimit >= nextLimit;
        pendingJumpRef.current = {
          identity: contentIdentity,
          anchor,
          nextLimit,
          minReadSerial: joinsActive ? active.serial : messageReadSerial.current + 1,
        };
        setJumpLoading(true);
        // 同宽失败重试必须真的发一轮请求，尤其不能把失败的 MAX_LIMIT 当成搜索过。
        if (currentPageMissing && !joinsActive) setRefreshTick((tick) => tick + 1);
        setLimit((current) => Math.max(current, nextLimit));
      } else {
        setBookmarkJumpMiss(true);
      }
    },
    // setLimit 是 useState 稳定 setter（恒等），列入 deps 只为如实申报引用，
    // 不改变本回调随 limit/scrollAnchorIntoView 变化的重建时机。
    [
      contentIdentity,
      limit,
      committedMessages,
      scrollAnchorIntoView,
      setLimit,
      nativeRoute,
      nativeConversation,
      setShowNativeHistory,
    ]
  );

  useEffect(() => {
    const anchor = pendingSourceJump.current;
    if (anchor === null) return;
    pendingSourceJump.current = null;
    handleJumpBookmark(anchor);
  }, [nativeConversation, handleJumpBookmark]);

  // 自动加载跳转的续查只消费已采纳且覆盖本轮请求的真实页。旧 200 页的
  // passive effect 或折叠/展开引起的回调变化，即使看到刚登记的 400 请求也不得
  // 推进；用户同时手动扩窗时可用更大的真实页，不能把页宽退回较小值。
  // 声明在滚动对齐 effect 之后：跳转滚动覆盖「落底」对齐。
  useEffect(() => {
    const pj = pendingJumpRef.current;
    if (pj === null) return;
    if (pj.identity !== contentIdentity) {
      pendingJumpRef.current = null;
      setJumpLoading(false);
      return;
    }
    const havePage =
      committedMessages !== null &&
      committedMessages.requestedLimit >= pj.nextLimit &&
      committedMessages.serial >= pj.minReadSerial;
    if (havePage && scrollAnchorIntoView(pj.anchor)) {
      pendingJumpRef.current = null;
      setJumpLoading(false);
      return;
    }
    // 失败也须是本轮实际请求的结局；旧失败的 passive effect 不能吞掉同宽重试。
    if (
      failedMessageRead?.identity === pj.identity &&
      failedMessageRead.requestedLimit >= pj.nextLimit &&
      failedMessageRead.serial >= pj.minReadSerial &&
      failedMessageRead.serial === messageReadSerial.current
    ) {
      pendingJumpRef.current = null;
      setJumpLoading(false);
      setBookmarkJumpFailed(true);
      return;
    }
    if (!havePage) return;
    if (committedMessages.requestedLimit < MAX_LIMIT) {
      const next = Math.min(committedMessages.requestedLimit + PAGE_LIMIT, MAX_LIMIT);
      pendingJumpRef.current = { ...pj, nextLimit: next };
      setLimit((current) => Math.max(current, next));
      return;
    }
    pendingJumpRef.current = null;
    setJumpLoading(false);
    setBookmarkJumpMiss(true);
  }, [contentIdentity, committedMessages, failedMessageRead, scrollAnchorIntoView]);

  const dshQuestionInstance = session.agentType === "dsh" ? session.dshInstanceId : undefined;
  const lastDshInput = dshQuestionInstance
    ? messages
        ?.slice()
        .reverse()
        .find((message) => message.kind !== "thinking")
    : undefined;
  const dshTranscriptWaiting =
    !isSummary &&
    lastDshInput?.kind === "tool-call" &&
    lastDshInput.toolName === "ask_user_question";
  const {
    renderQuestions: renderDshQuestions,
    groupKey: dshQuestionKey,
    approvals: liveApprovals,
  } = useDshSessionQuestions(
    dshQuestionInstance,
    session.id,
    refreshTick,
    dshTranscriptWaiting ? (lastDshInput?.seq ?? null) : null
  );
  const dshConsoleAction = (
    <button
      type="button"
      data-testid="dsh-pending-console"
      className="composer-entry shrink-0 disabled:opacity-50"
      disabled={consoleOpening}
      onClick={() => void openConsole()}
    >
      <ExternalLink aria-hidden="true" size={12} />
      {i18n.t("mobile.console.open")}
    </button>
  );
  // waiting 也可能是中断或错误。只认宿主未决审批块，不从工具参数推断权限。
  const dshApprovals =
    dshWaitingScope && approvalScope === dshWaitingScope && !error
      ? messages?.flatMap((message) =>
          message.kind === "tool-call"
            ? (message.blocks ?? []).flatMap((block) =>
                block.kind === "dshApproval"
                  ? [{ tool: message.toolName, args: message.toolArgs, ...block }]
                  : []
              )
            : []
        )
      : undefined;
  const dshApprovalCard = !!dshApprovals?.length && (
    <DshApprovalCard rows={dshApprovals} live={liveApprovals} consoleAction={dshConsoleAction} />
  );
  const dshQuestionCard =
    dshQuestionInstance &&
    renderDshQuestions(
      !dshApprovalCard && (dshTranscriptWaiting || session.status === "waiting") && (
        <div className="flex items-center gap-2 px-3 py-2 text-xs text-[var(--mut)]">
          <span>
            {i18n.t(
              dshTranscriptWaiting
                ? "mobile.dshQuestions.consoleFallback"
                : "mobile.dshQuestions.waitingConsole"
            )}
          </span>
          {dshConsoleAction}
        </div>
      ),
      !isSummary
    );
  // 进入详情默认滚到最底部（最新消息在下方，用户裁决 2026-09-16）；且
  // 「加载更早消息」重拉后**保持原阅读位置**——记录重拉前的滚动高度差，
  // 新内容（更早消息）插在顶部后把差值补回去，视线不跳。
  // P2-B：轮询刷新（F6）数据落地时，仅在刷新前采样为贴底（距底 <120px）才
  // 跟随落底——上翻阅读历史时不被每 10s 拽回底部；首次加载与手动刷新
  // （pollFollowRef 初值 true / retry 置 true）仍无条件落底。
  // T05：挂载后首次数据落地时，若会话工作区记录了「读历史」（followBottom=false），
  // 恢复 scrollTop 而非落底；贴底会话仍按既有行为落底。只在首次做一次（ref 门），
  // 后续轮询/翻页仍走 P2-B 采样语义。
  // 依赖 messages（而非 limit）：只在数据真正落地后执行一次对齐
  useEffect(() => {
    const el = messageAreaRef.current;
    if (!el || messages === null || nativeConversation) return;
    const pending = pendingScrollRef.current;
    if (pending !== null) {
      // 回补：新高度 - 旧高度 = 顶部插入量，往下偏移同等距离保持视线
      const inserted = el.scrollHeight - pending.prevHeight;
      el.scrollTop = pending.prevTop + Math.max(0, inserted);
      pendingScrollRef.current = null;
      return;
    }
    if (!restoredScrollRef.current) {
      restoredScrollRef.current = true;
      const initial = initialScrollRef.current;
      if (!initial.followBottom) {
        // 会话工作区记录了历史阅读位置：恢复锚点，并保持「不跟随轮询落底」
        el.scrollTop = initial.scrollTop;
        pollFollowRef.current = false;
        setShowJump(el.scrollHeight - el.scrollTop - el.clientHeight > JUMP_SHOW_THRESHOLD_PX);
        setShowJumpTop(el.scrollTop > JUMP_SHOW_THRESHOLD_PX);
        return;
      }
    }
    if (!pollFollowRef.current) return; // P2-B：上翻阅读中的轮询刷新不动滚动位置
    el.scrollTop = el.scrollHeight; // 首次（或手动刷新后）落到底部
  }, [messages, nativeConversation, dshQuestionKey]);

  useLayoutEffect(() => {
    const el = messageAreaRef.current;
    if (nativeConversation && currentNative && el && pollFollowRef.current)
      el.scrollTop = el.scrollHeight;
  }, [currentNative, nativeConversation]);

  // 是否渲染折叠切换头：过程消息 + 总结模式下的「更早 assistant」；
  // 最终 assistant 总结直显正文（不给「更早的回复」头）。
  // T1：plan 不在列 → 无折叠头（常驻计划卡片，不可折——与 isCollapsed 恒展开配套；
  // 因此 toggleableMessages/总结横幅折叠计数天然不含 plan）
  // T13：只有明确过程类别可折叠；user/assistant 正文与最终答复不因总结态被折叠。
  // 非总结态下 wire 默认展开的过程条目也保留折叠入口（process-collapse 才能生效）。
  const isToggleable = (m: SessionMessage) => isProcessFoldable(m);

  // Bug 8（M3 验收）：总结模式折叠提示。折叠数 = 当前被折叠的可折叠条数——
  // 70 条过程消息被静默折叠会被误读为「内容被截」，顶部提示行 + 展开/收起全部
  // 消除歧义（折叠本身是正确行为，不改动折叠语义）。
  // useMemo 保持引用稳定（expandAll 依赖它，逐渲染新建会让 useCallback 每拍失效）
  const toggleableMessages = useMemo(
    () => (messages !== null ? messages.filter(isToggleable) : []),
    [messages]
  );
  const collapsedCount = toggleableMessages.filter((m) => isCollapsed(m, messageKeyOf(m))).length;

  const expandAll = useCallback(() => {
    // 模式位复位 + 覆盖表强制展开（false = 强制展开）：只复位模式位不够——
    // wire 默认 thinking/tool-call 是折叠的，复位后它们会缩回去
    setProcessAllCollapsed(false);
    setExpandedOverride((prev) => {
      const next = new Map(prev);
      // 覆盖表值语义 = 强制折叠与否（false = 强制展开，见 isCollapsed）
      for (const m of toggleableMessages) next.set(messageKeyOf(m), false);
      return next;
    });
  }, [toggleableMessages, messageKeyOf]);

  const collapseAll = useCallback(() => {
    // 修复（2026-10-04）：旧实现只清空覆盖表 = 回落 wire 默认，而运行态默认
    // tool-result 展开 → 未手动折叠过任何条时点击是 no-op，且「全折叠」在运行态
    // 不可达。改为**置模式位**（isCollapsed 消费）：覆盖既有条目与后续新条目
    // （sticky）；同时清覆盖表，甩掉历史单条展开的残留。
    setProcessAllCollapsed(true);
    setExpandedOverride(new Map());
  }, []);

  // ===== C11：过程快捷键（工作区顶栏唯一入口）=====
  // codex 投影响应段折叠由 TurnActivityGroup 自身维护；本组件只转发信号与状态。
  const [codexBatchState, setCodexBatchState] = useState<{
    available: boolean;
    allCollapsed: boolean;
  }>({ available: false, allCollapsed: false });
  const handleCodexBatchState = useCallback(
    (state: { available: boolean; allCollapsed: boolean }) => {
      setCodexBatchState((prev) =>
        prev.available === state.available && prev.allCollapsed === state.allCollapsed
          ? prev
          : state
      );
    },
    []
  );
  const nativeProcessMessages = useMemo(
    () => currentNative?.messages.filter((message) => isProcessKind(message.kind)) ?? [],
    [currentNative]
  );
  const nativeFoldKeys = useMemo(() => nativeProcessKeys(currentNative), [currentNative]);
  const currentNativeFold =
    nativeFold?.sessionId === session.id && nativeFold.bindingToken === currentNative?.bindingToken
      ? nativeFold
      : null;
  const isNativeProcessCollapsed = (message: SessionMessage) => {
    const key = nativeFoldKeys.get(message.seq);
    const override = key === undefined ? undefined : currentNativeFold?.overrides.get(key);
    return override ?? currentNativeFold?.collapsed ?? true;
  };
  const allNativeProcessCollapsed = nativeProcessMessages.every(isNativeProcessCollapsed);
  const nativeProcessFold = {
    isCollapsed: isNativeProcessCollapsed,
    onToggle: (message: SessionMessage) => {
      const key = nativeFoldKeys.get(message.seq);
      if (!currentNative || key === undefined) return;
      const overrides = new Map(currentNativeFold?.overrides);
      overrides.set(key, !isNativeProcessCollapsed(message));
      setNativeFold({
        sessionId: currentNative.sessionId,
        bindingToken: currentNative.bindingToken,
        collapsed: currentNativeFold?.collapsed ?? true,
        overrides,
      });
    },
  };
  const nativeProcessToggle = useMemo(
    () =>
      currentNative && nativeProcessMessages.length > 0
        ? {
            allCollapsed: allNativeProcessCollapsed,
            onToggle: () =>
              setNativeFold({
                sessionId: currentNative.sessionId,
                bindingToken: currentNative.bindingToken,
                collapsed: !allNativeProcessCollapsed,
                overrides: new Map(),
              }),
          }
        : undefined,
    [currentNative, nativeProcessMessages.length, allNativeProcessCollapsed]
  );

  const processAvailable = nativeConversation
    ? nativeProcessToggle !== undefined
    : codexProjectionActive
      ? codexBatchState.available
      : toggleableMessages.length > 0;
  const allProcessCollapsed = nativeConversation
    ? allNativeProcessCollapsed
    : codexProjectionActive
      ? codexBatchState.allCollapsed
      : toggleableMessages.length > 0 && collapsedCount === toggleableMessages.length;
  useEffect(() => {
    onProcessControlChange?.({ available: processAvailable, allCollapsed: allProcessCollapsed });
  }, [onProcessControlChange, processAvailable, allProcessCollapsed]);
  const lastProcessSignalRef = useRef(processToggleSignal);
  useEffect(() => {
    if (processToggleSignal === undefined) return;
    if (lastProcessSignalRef.current === processToggleSignal) return;
    lastProcessSignalRef.current = processToggleSignal;
    // codex 投影：信号由 TurnActivityGroup 的 batchToggleSignal 消费（同一顶层入口）
    if (nativeConversation) {
      nativeProcessToggle?.onToggle();
      return;
    }
    if (codexProjectionActive) return;
    if (toggleableMessages.length === 0) return;
    if (collapsedCount === toggleableMessages.length) expandAll();
    else collapseAll();
  }, [
    processToggleSignal,
    nativeConversation,
    nativeProcessToggle,
    codexProjectionActive,
    toggleableMessages,
    collapsedCount,
    expandAll,
    collapseAll,
  ]);

  // Bug 1（M3 验收）：条数到顶（length >= limit）**或**后端报告头部截断（truncated，
  // 胖单行吃满字节窗的会话条数恒小于 limit）任一成立即提供「加载更早消息」
  const hasLoadMore =
    messages !== null && !error && (messages.length >= limit || truncated) && limit < MAX_LIMIT;

  // 锚 → 书签查找表（消息角标用；渲染期 O(1) 直读，避免每条消息 find）
  const bookmarkByAnchor = useMemo(() => new Map(bookmarks.map((b) => [b.anchor, b])), [bookmarks]);

  // 「跳到最新」：距底超阈值时显示（onScroll 驱动）；点击瞬时落底并立即恢复
  // 轮询跟随（P2-B 采样语义不变——跳底本就是「我要贴底」的明确意图）。
  // 「跳到顶部」（2026-09-20 归档对齐批）：距顶超阈值时显示，点击落 0——
  // 上滑离开顶部后一键回顶，不触碰轮询跟随语义（落顶即视为上翻阅读中）
  //
  // T05：滚动位置 / 是否贴底写回会话工作区。滚动事件高频，写回节流 250ms；
  // 节流只影响中间态，**最后位置**由「重新挂载 / 返回看板 / 卸载」的 flush 保证。
  const flushScrollPosition = useCallback(() => {
    if (scrollWriteTimerRef.current !== null) {
      clearTimeout(scrollWriteTimerRef.current);
      scrollWriteTimerRef.current = null;
    }
    const pos = lastScrollPosRef.current;
    if (pos === null) return;
    scrollWriteAtRef.current = Date.now();
    updateWorkspaceRef.current({ scrollTop: pos.scrollTop, followBottom: pos.followBottom });
  }, []);

  const handleAreaScroll = useCallback(() => {
    const el = messageAreaRef.current;
    if (!el) return;
    setShowJump(el.scrollHeight - el.scrollTop - el.clientHeight > JUMP_SHOW_THRESHOLD_PX);
    setShowJumpTop(el.scrollTop > JUMP_SHOW_THRESHOLD_PX);

    const pos = { scrollTop: el.scrollTop, followBottom: isNearBottom(el) };
    lastScrollPosRef.current = pos;
    const now = Date.now();
    const elapsed = now - scrollWriteAtRef.current;
    if (elapsed >= 250) {
      scrollWriteAtRef.current = now;
      updateWorkspaceRef.current(pos);
    } else if (scrollWriteTimerRef.current === null) {
      scrollWriteTimerRef.current = setTimeout(() => {
        scrollWriteTimerRef.current = null;
        const latest = lastScrollPosRef.current;
        if (latest === null) return;
        scrollWriteAtRef.current = Date.now();
        updateWorkspaceRef.current(latest);
      }, 250 - elapsed);
    }
  }, []);

  // 卸载（返回看板 / 切会话）时把最后阅读位置 flush 掉——节流窗口内的滚动不丢
  useEffect(
    () => () => {
      flushScrollPosition();
    },
    [flushScrollPosition]
  );

  const jumpToLatest = useCallback(() => {
    const el = messageAreaRef.current;
    if (!el) return;
    pollFollowRef.current = true;
    el.scrollTop = el.scrollHeight;
    setShowJump(false);
    lastScrollPosRef.current = { scrollTop: el.scrollTop, followBottom: true };
    flushScrollPosition();
  }, [flushScrollPosition]);

  const jumpToTop = useCallback(() => {
    const el = messageAreaRef.current;
    if (!el) return;
    el.scrollTop = 0;
    setShowJumpTop(false);
    lastScrollPosRef.current = { scrollTop: 0, followBottom: isNearBottom(el) };
    flushScrollPosition();
  }, [flushScrollPosition]);

  /** T05：返回看板前把最后阅读位置写回（节流窗口内的滚动不丢） */
  const handleBack = useCallback(() => {
    flushScrollPosition();
    onBack();
  }, [flushScrollPosition, onBack]);

  // 书签条（两个布局分支共用同一份 JSX）。C11 起过程批量开关上收到工作区顶栏
  // （唯一入口），书签条不再挂第二份「过程」开关。
  // 书签条（两个布局分支共用同一份 JSX）。processToggle：过程一键折叠开关
  // （2026-09-20）——运行态与总结态都可用（与 summary-banner 的差别就在不看 isSummary）；
  // 无可折叠过程消息时不渲染。allCollapsed = 当前全部折叠 → 按钮动作变为全部展开
  // （2026-10-04 起运行态真正可达：collapseAll 置模式位，见其注释）
  const bookmarkBar = (
    <BookmarkBar
      bookmarks={bookmarks}
      atLimit={bookmarks.length >= BOOKMARK_LIMIT}
      onAdd={handleAddBookmark}
      onJump={handleJumpBookmark}
      onRemove={handleRemoveBookmark}
      onClear={handleClearBookmarks}
    />
  );

  // ===== Task 7：定位状态条 =====
  // 搜索中/命中/范围内未命中/真正到头/失败各自文案；失败提供「重试」（新动作），
  // 被窄屏关闭的预览提供「返回文件预览」；**未命中不提供任何“继续加载”入口**。
  const jumpBanner =
    artifactJump.state.phase === "idle" ? null : (
      <div
        data-testid="artifact-jump-banner"
        data-phase={artifactJump.state.phase}
        data-failure-kind={artifactJump.state.failure?.kind ?? undefined}
        className={`mb-2 flex shrink-0 items-start gap-2 rounded-lg px-3 py-2 text-xs ${
          artifactJump.state.phase === "failed"
            ? "bg-rose-500/10 text-rose-700 dark:text-rose-400"
            : "bg-[var(--btnp)]/10 text-[var(--tx)]"
        }`}
      >
        <div className="min-w-0 flex-1">
          <p data-testid="artifact-jump-text">{artifactJumpText(artifactJump.state)}</p>
          {artifactJump.state.phase === "miss" && (
            <p data-testid="artifact-jump-hint" className="mt-0.5 text-[10px] opacity-80">
              {i18n.t("mobile.artifacts.locate.missHint")}
            </p>
          )}
        </div>
        {artifactJump.state.phase === "failed" && (
          <button
            type="button"
            data-testid="artifact-jump-retry"
            onClick={() => void artifactJump.retry()}
            className="shrink-0 rounded-full bg-[var(--cb)] px-2 py-0.5 text-xs text-[var(--tx)]"
          >
            {i18n.t("mobile.artifacts.locate.retry")}
          </button>
        )}
        {jumpReturnPreview !== null && artifactJump.state.phase !== "searching" && (
          <button
            type="button"
            data-testid="artifact-jump-return-preview"
            onClick={returnToJumpPreview}
            className="shrink-0 rounded-full bg-[var(--cb)] px-2 py-0.5 text-xs text-[var(--tx)]"
          >
            {jumpReturnPreview.open.kind === "file"
              ? i18n.t("mobile.artifacts.locate.returnPreview")
              : i18n.t("mobile.artifacts.locate.returnPanel")}
          </button>
        )}
        <button
          type="button"
          data-testid="artifact-jump-dismiss"
          aria-label={i18n.t("mobile.artifacts.locate.dismiss")}
          onClick={dismissJumpBanner}
          className="shrink-0 rounded-full p-0.5 text-[var(--mut)] hover:bg-[var(--cb)] dark:hover:bg-[var(--btnp)]"
        >
          <X size={12} />
        </button>
      </div>
    );

  // ===== 卡片停靠区（2026-10-04 用户裁决「问答弹窗出现在页面下半部」）=====
  // 审批/问答/模式三卡从「消息区上方」移到「消息区下方、composer 之上」——
  // InteractiveCard 的设计注释本就写明「交互只发生在底部交互卡，消息流只读」，
  // 顶部挂载是历史偏差，本批归位。长卡 max-h 内滚不把消息区挤没；composer 的
  // presence 提示（「请用上方卡片按钮应答」）与卡的相对位置保持成立。
  //
  // 挂载语义原样保留（只挪位置不改门）：
  // - ApproveCard：waiting ∨ 计划预期态（`approveMounted`，丁T1/T2 双门）；刷新
  //   靠 App 的 selected 同步（SSE/轮询），status 翻转即挂/卸，不重进页面；
  // - QuestionCard：**非结束态**挂载（丁T1 放宽），可用性由卡内 available 自隐兜底。
  //
  // 组件钥匙防线（T1 活状态流）：三卡与 composer 同层且都按会话强制重挂
  // （M9R P3），key 必须互异（approve-/question-/mode-/composer- 前缀）——同 key
  // 兄弟在红卡「停留期间插入/卸载」时会让 React 同 key 复用错乱（duplicate key
  // 警告 + 红卡卸不掉）。
  const dshTurnControl = useDshTurnControl(session, refreshTick);
  /** 任务 9（R-2）：旧写控件区的挂载规则——
   *  - 不可能是原生的会话（Codex / Claude / Kimi…）：**首帧就挂**，与历史行为逐字一致
   *    （绝不因为一条 send-info 而延后审批 UI）；
   *  - 可能是原生的会话（OpenCode）：等路由判定。已归原生 → 不挂；判定为 legacy → 挂；
   *    send-info 失败或策略未知时保留原生入口并禁旧；成功重读后按公开 RoutingView
   *    的策略、实际归属和 legacyAllowed 决定是否挂载。
   *  未判定期间不挂的唯一原因：QuestionCard / ApproveCard 挂载即各打一发探针，
   *  「路由未知就先探」会在原生会话上留下无意义的旧链路请求（复审 F6）。 */
  const dockMounted =
    !nativeRoute && (!couldBeNative || (routeDecided && interactionRoute === "legacy"));
  // 展开只改变布局，保留同一张卡及其草稿、导航和在途动作。
  const [terminalQuestionAvailable, setTerminalQuestionAvailable] = useState(false);
  const questionSheetKey = codexProjectionActive
    ? activeGroup && activeGroup.live.length > 0
      ? `${session.id}:${activeGroup.key}`
      : null
    : terminalQuestionAvailable && !isSummary && !appForm && !isZcodeSession
      ? `${session.id}:terminal`
      : null;

  const cardDock = dockMounted && (
    <>
      {session.agentType === "codex" && !appForm && !codexProjectionActive && (
        <p
          data-testid="codex-cli-readonly-hint"
          role="note"
          className="mb-1 px-1 text-xs text-[var(--mut)]"
        >
          {i18n.t("mobile.codex.readOnlyQuestionHint")}
        </p>
      )}
      <QuestionDock pendingKey={questionSheetKey} testId="card-dock" controlPrefix="question-sheet">
        {/* T09/T10：Desktop 会话的**原生卡优先**——投影里已有原生 pending（命令/文件/
          权限/问答）时不再挂旧 TUI 屏读卡，避免同一事件两张卡（一张永远读不到
          终端选项）。终端会话（codexState === null）保持原 ApproveCard 行为。 */}
        {approveMounted &&
          !appForm &&
          !(
            codexState !== null &&
            codexProjectionActive &&
            (codexState.pending.length > 0 || (codexState.asyncQuestions?.length ?? 0) > 0)
          ) &&
          (planFeedbackActive ? null : (
            <ApproveCard
              expectedHostId={expectedHostId}
              key={`approve-${session.id}`}
              session={session}
              onPlanFeedbackReady={() => setPlanFeedbackActive(true)}
            />
          ))}
        {planFeedbackActive && (
          <PlanFeedbackBar
            expectedHostId={expectedHostId}
            key={`plan-fb-${session.id}`}
            sessionId={session.id}
            onDismiss={() => setPlanFeedbackActive(false)}
          />
        )}
        {/* 任务 11-A：Codex App 无有效 IPC 卡片时展示只读待决卡片与 Stop 逃生入口。 */}
        {appForm &&
          session.agentType === "codex" &&
          codexPendingCards.length > 0 &&
          !(
            codexState !== null &&
            codexProjectionActive &&
            (codexState.pending.length > 0 || (codexState.asyncQuestions?.length ?? 0) > 0)
          ) && (
            <CodexReadonlyPendingCard
              cards={codexPendingCards}
              stopEscape={
                windowsOrdinaryStop && effectiveStopEscape
                  ? { ...effectiveStopEscape, available: winStop.canStop }
                  : effectiveStopEscape
              }
              stopping={codexTurnControl.stopping}
              onStopEscape={() => {
                if (codexTurnControl.openStopConfirmation) codexTurnControl.openStopConfirmation();
                else void codexTurnControl.stop();
              }}
            />
          )}
        {windowsOrdinaryStop && (
          <>
            <WindowsCodexStopConfirmation control={winStop} />
            <WindowsCodexStopStatus control={winStop} />
            {codexState === null && (
              <WindowsCodexStopAttemptCard control={winStop} readOnly={attachmentsReadOnly} />
            )}
          </>
        )}
        {/* 任务 11-C：停止完成后提示自然语言续发并保持本地队列暂停。 */}
        {appForm &&
          session.agentType === "codex" &&
          codexTurnControl.result?.kind === "interrupted" && (
            <p
              className="mx-3 mb-2 rounded-lg border border-emerald-500/30 bg-emerald-500/10 px-3 py-2 text-xs text-emerald-800 dark:text-emerald-200"
              data-testid="codex-interrupted-followup-banner"
            >
              {i18n.t("mobile.codex.queue.interruptedFollowUpGuide")}
            </p>
          )}
        {/* M2：Windows Codex App 纯文本路由的服务端结论（只读）。 */}
        {currentCodexSendInfo?.codexWindowsText &&
          (() => {
            const wt = currentCodexSendInfo.codexWindowsText;
            const isOrdinaryNative = wt.environment === "ordinary_native";
            const prefCopy = !isOrdinaryNative ? windowsCodexTextPreferenceCopy(wt) : null;
            const envCopy = !isOrdinaryNative ? windowsCodexTextEnvironmentCopy(wt) : null;
            const presCopy = !isOrdinaryNative ? windowsCodexTextPresentationCopy(wt) : null;
            const reasonCopy = wt.reasonCode ? windowsCodexTextReasonCopy(wt.reasonCode) : null;
            const diagCopy = windowsCodexTextDiagnosticCopy(wt.diagnosticCode);
            if (!prefCopy && !envCopy && !presCopy && !reasonCopy && !diagCopy) return null;
            return (
              <div data-testid="codex-windows-text-state" className="text-xs text-[var(--mut)]">
                {prefCopy && <p data-testid="codex-windows-text-preference-on">{prefCopy}</p>}
                {envCopy && <p data-testid="codex-windows-text-environment-inactive">{envCopy}</p>}
                {presCopy && <p data-testid="codex-windows-text-presentation">{presCopy}</p>}
                {reasonCopy && <p data-testid="codex-windows-text-reason">{reasonCopy}</p>}
                {diagCopy && <p data-testid="codex-windows-text-diagnostic">{diagCopy}</p>}
              </div>
            );
          })()}
        {/* 2026-10-20 复审 P2：Codex 控件**不跟随**旧 `isSummary`（idle/finished 时
          QuestionCard 的总结态隐藏条件）；能力、pending、屏障与队列按投影真实状态
          展示。QuestionCard 仍保持原总结态门（终端卡行为不变）。 */}
        {axSendInfo !== null && (
          <p data-testid="codex-ax-send-note" className="text-xs text-[var(--mut)]">
            {codexAxStatusCopy(axSendInfo)}
          </p>
        )}
        {codexState !== null ? (
          <>
            {/* R16：App 会话不再挂"总能力徽标"（逐操作工具栏已承担解释职责）；
              CLI/兼容会话仍保留横幅（它承载 stale/探测骨架语义）。 */}
            {!appForm ? (
              <CodexAvailabilityBanner
                key={`codex-banner-${session.id}`}
                availability={codexState.availability}
                stale={codexState.stale}
                probeStatus={codexState.probeStatus}
                sendAttemptable={codexSendGate}
              />
            ) : (
              // R16：App 会话去掉"总能力徽标"，但**stale（断链/换代）必须如实显示**。
              // 普通 Windows 原生模式不依赖旧 Desktop IPC，不再弹陈旧的 IPC 断连横幅。
              axSendInfo === null &&
              nqSendInfo === null &&
              currentCodexSendInfo?.codexWindowsText?.environment !== "ordinary_native" &&
              codexState.stale && (
                <p
                  data-testid="codex-stale-note"
                  className="text-xs text-amber-700 dark:text-amber-400"
                >
                  {i18n.t("mobile.codex.staleBanner")}
                </p>
              )
            )}
            {appForm && adaptHintVisible && (
              <div
                data-testid="codex-adapt-hint-inline"
                className="rounded-xl border border-[var(--bd)] bg-[var(--cd)] px-3 py-2 text-xs text-[var(--mut)]"
              >
                <p>{i18n.t("mobile.codex.adapt.hint")}</p>
                <button
                  type="button"
                  data-testid="codex-adapt-hint-dismiss"
                  onClick={dismissAdaptHint}
                  className="mt-1 underline"
                >
                  {i18n.t("mobile.codex.adapt.hintOk")}
                </button>
              </div>
            )}
            <CodexOperationToolbar
              key={`codex-ops-${session.id}`}
              operations={
                nqHistoryActive ||
                currentCodexSendInfo?.codexWindowsText?.environment === "ordinary_native"
                  ? undefined
                  : codexDisplay.operations
              }
              reconnecting={codexDisplay.reconnecting}
              identityPending={codexDisplay.identityPending}
              onOpenDetails={() => setCodexAdaptOpen(true)}
            />
            {codexAdaptOpen && (
              <CodexAdaptSheet
                key={`codex-adapt-${session.id}`}
                sessionId={session.id}
                open={codexAdaptOpen}
                onClose={() => setCodexAdaptOpen(false)}
                // R07：能力表消费**页面同版**事实（含展示缓存补过的 support），
                // 不读独立 GET 的旧快照。
                effectiveOperations={nqSendInfo === null ? codexDisplay.operations : undefined}
                axSendInfo={axSendInfo}
                nativeQueue={nqSendInfo !== null}
                windowsText={currentCodexSendInfo?.codexWindowsText}
              />
            )}
            {/* 2026-10-28 用户裁决：只展示当前有效交互卡——当前可答组，或本机
              已发出过动作的待核对组；已答/无锚 unknown 不再有历史入口。 */}
            {codexProjectionActive && (
              <div
                data-testid="codex-question-dock-cards"
                data-question-sheet-branch
                className="contents"
              >
                {/* 2026-11-04：已收纳组恢复入口——收纳只隐藏本机展示，误点可撤销。 */}
                {inbox.archivedGroups.length > 0 && (
                  <button
                    type="button"
                    data-testid="codex-archived-groups"
                    onClick={() => {
                      for (const group of inbox.archivedGroups) {
                        const first = group.members[0];
                        if (!first) continue;
                        window.sessionStorage.removeItem(
                          `codex:group-archived:${session.id}:${first.sourceTurnId}:${first.sourceItemId}`
                        );
                      }
                      setQueueTick((tick) => tick + 1);
                    }}
                    className="flex w-full items-center justify-between rounded-xl border border-[var(--bd)] bg-[var(--cd)] px-3 py-1.5 text-left text-xs text-[var(--mut)]"
                  >
                    <span>
                      {i18n.t("mobile.codex.async.archivedGroupsCount", {
                        count: inbox.archivedGroups.length,
                      })}
                    </span>
                    <span className="underline">{i18n.t("mobile.codex.async.restoreGroup")}</span>
                  </button>
                )}
                {pendingForDock.map((p) => {
                  const marker = pendingCollapseKey(p.requestKey, p.contextToken);
                  const collapsed = pendingIsCollapsed(p.requestKey, p.contextToken);
                  return (
                    <div
                      key={`codex-pending-${session.id}-${p.requestKey}`}
                      ref={(el) => {
                        if (el && justExpandedMarker.current === marker) {
                          justExpandedMarker.current = null;
                          el.focus();
                        }
                      }}
                      tabIndex={-1}
                    >
                      <div hidden={collapsed}>
                        <PendingRequestCard
                          sessionId={session.id}
                          request={p}
                          writeLocked={codexState.stale}
                          onLocalSkip={
                            p.kind === "user_input"
                              ? () => pendingSkip(p.requestKey, p.contextToken)
                              : undefined
                          }
                        />
                      </div>
                      {collapsed && (
                        <button
                          type="button"
                          data-testid="codex-pending-local-restore"
                          ref={(el) => {
                            if (el && justCollapsedMarker.current === marker) {
                              justCollapsedMarker.current = null;
                              el.focus();
                            }
                          }}
                          onClick={() => {
                            justExpandedMarker.current = marker;
                            pendingRestore(p.requestKey, p.contextToken);
                          }}
                          className="flex w-full items-center justify-between rounded-xl border border-[var(--bd)] bg-[var(--cd)] px-3 py-1.5 text-left text-xs text-[var(--mut)]"
                        >
                          <span>{i18n.t("mobile.codex.pending.localRestore")}</span>
                        </button>
                      )}
                    </div>
                  );
                })}
                {/* T04（spec §3.2）：其余有效组收进**唯一**「另有 N 组」入口（不常驻 N 行）；
                  展开后可切任意组；已答组不计数（inbox 已过滤）。组卡片仍全部挂载
                  （hidden 控制），切组/收起/展开不卸载组件——草稿与在途状态不丢。 */}
                {otherGroups.length > 0 && (
                  <div>
                    <button
                      type="button"
                      data-testid="codex-other-groups"
                      aria-expanded={otherGroupsOpen}
                      onClick={() => setOtherGroupsOpen((open) => !open)}
                      className="flex w-full items-center justify-between rounded-xl border border-[var(--bd)] bg-[var(--cd)] px-3 py-1.5 text-left text-xs text-[var(--mut)]"
                    >
                      <span>
                        {i18n.t("mobile.codex.async.otherGroupsCount", {
                          count: otherGroups.length,
                        })}
                      </span>
                      <span className="underline">
                        {i18n.t(
                          otherGroupsOpen
                            ? "mobile.codex.async.dismiss"
                            : "mobile.codex.async.historyExpand"
                        )}
                      </span>
                    </button>
                    {otherGroupsOpen &&
                      otherGroups.map((group) => (
                        <button
                          key={`codex-group-item-${session.id}-${group.key}`}
                          type="button"
                          data-testid="codex-group-item"
                          data-group-key={group.key}
                          onClick={() => {
                            setActiveGroupKey(group.key);
                            setOtherGroupsOpen(false);
                          }}
                          className="mt-1 flex w-full items-center justify-between rounded-xl border border-[var(--bd)] bg-[var(--cd)] px-3 py-1.5 text-left text-xs text-[var(--mut)]"
                        >
                          <span>
                            {group.live.length > 0
                              ? i18n.t("mobile.codex.async.otherGroup", {
                                  count: group.live.length,
                                })
                              : i18n.t("mobile.codex.async.verifyGroup", {
                                  count: group.members.length,
                                })}
                          </span>
                          <span className="underline">
                            {i18n.t("mobile.codex.async.openGroup")}
                          </span>
                        </button>
                      ))}
                  </div>
                )}
                {inbox.panelGroups.map((group) => {
                  // 单题 skip 入口资格（与草稿归属分开判定）：唯一 canonical descriptor
                  // 的统一决策事实（merged view）+ 来源完整 + 来源单题 + 成员单题 +
                  // 题体一致 + display 账未失效（descriptor 属 display 账）。
                  const startFact = qsDerived?.startFactFor(group.key, group.members) ?? null;
                  const skipEligible =
                    qsDerived !== null &&
                    !qsDerived.displayInvalid &&
                    startFact !== null &&
                    startFact.view.decision === "active" &&
                    startFact.sourceComplete &&
                    startFact.sourceQuestionCount === 1 &&
                    group.members.length === 1;
                  return (
                    <div
                      key={`codex-group-panel-${session.id}-${group.key}`}
                      data-testid={`codex-group-panel-${group.key}`}
                      data-question-sheet-branch
                      hidden={group.isArchived || group.key !== activeGroup?.key}
                    >
                      <AsyncQuestionGroupCard
                        sessionId={session.id}
                        questions={group.members}
                        fontScale={fontScale}
                        questionDisplayGroup={startFact?.view}
                        onChanged={() => setQueueTick((tick) => tick + 1)}
                        onArchive={() => {
                          // 本机收纳：写 sessionStorage 标记 → inbox 重新计算即隐藏。
                          // 不向桌面发送任何动作（契约）。桌面若有新回合，题目换代后
                          // sourceTurnId/sourceItemId 变化 → 新 key → 卡自然重现。
                          const first = group.members[0];
                          if (!first) return;
                          window.sessionStorage.setItem(
                            `codex:group-archived:${session.id}:${first.sourceTurnId}:${first.sourceItemId}`,
                            "1"
                          );
                          setQueueTick((tick) => tick + 1);
                        }}
                      />
                      {skipEligible && startFact !== null && (
                        <QuestionSkipControls
                          sessionId={session.id}
                          view={startFact.view}
                          gateFact={startFact.gateFact}
                          disabled={codexState.stale}
                          onChanged={onSkipChanged}
                        />
                      )}
                    </div>
                  );
                })}
                {/* 跳过历史恢复区：每 gid 一条（ledger 真实承接）。skipped → 恢复入口 +
                  原生效果如实展示；active → 只读记录（无伪可答、无新 skip）。题文 =
                  历史快照 / 已证唯一 current 借文 / 诚实 source 标识；role=group +
                  aria 区分多条目。 */}
                {skipHistoryEntries.map(({ gid, view, gateFact, title, label }) => (
                  <QuestionSkipControls
                    key={`question-skip-history-${session.id}-${gid}`}
                    sessionId={session.id}
                    view={view}
                    gateFact={gateFact}
                    readOnly={view.decision !== "skipped"}
                    disabled={codexState.stale}
                    onChanged={onSkipChanged}
                    questionTitle={title}
                    ariaLabel={label}
                  />
                ))}
                {qsDerived !== null && qsDerived.displayInvalid && (
                  <p
                    data-testid="codex-question-skip-invalid"
                    className="text-xs text-amber-700 dark:text-amber-400"
                  >
                    {i18n.t("mobile.codex.skip.invalidFacts")}
                  </p>
                )}
              </div>
            )}
            {(!nqHistoryActive ||
              nqSendInfo?.codexWindowsText?.environment === "ordinary_native" ||
              nqSendInfo?.queueLocalOnly === true) &&
              (() => {
                const queueNativeMode =
                  nqSendInfo?.codexWindowsText?.environment === "ordinary_native" ||
                  nqSendInfo?.queueLocalOnly === true ||
                  nqSendInfo?.route === "desktop_native_queue";
                return (
                  <CodexQueuePanel
                    key={`codex-queue-${session.id}`}
                    sessionId={session.id}
                    refreshSignal={queueTick}
                    onQueueStateChanged={bumpSendInfo}
                    onEditDraft={enqueueEditDraft}
                    draftRevision={effectiveDraftVersion}
                    hasDraft={composerHasDraft}
                    keepEditDraftOnUnmount
                    disconnected={
                      queueNativeMode
                        ? false
                        : codexState.stale || codexState.availability === "unavailable"
                    }
                    readOnly={attachmentsReadOnly}
                    nativeQueueMode={queueNativeMode}
                    turnControl={appForm ? codexTurnControl : undefined}
                    windowsStopCard={
                      windowsOrdinaryStop ? (
                        <WindowsCodexStopAttemptCard
                          control={winStop}
                          readOnly={attachmentsReadOnly}
                        />
                      ) : undefined
                    }
                  />
                );
              })()}
            {!codexProjectionActive && !isSummary && !appForm && (
              <QuestionCard
                expectedHostId={expectedHostId}
                key={`question-${session.id}`}
                session={session}
                fontScale={fontScale}
                onAvailabilityChange={setTerminalQuestionAvailable}
              />
            )}
          </>
        ) : appForm ? (
          // App 会话尚无投影：如实显示"连接中"，**不回退终端屏读卡**。
          <p
            data-testid="codex-connecting"
            className="rounded-xl border border-[var(--bd)] bg-[var(--cd)] px-3 py-2 text-xs text-[var(--mut)]"
          >
            {i18n.t("mobile.codex.ops.connecting")}
          </p>
        ) : (
          // ZCode：原生 pending 只在 `ZcodeControlPanel` 里渲染（R1）；旧终端问答卡
          // 一律不挂载——它不是原生降级卡，残留只会与官方卡并存。
          !isSummary &&
          !isZcodeSession &&
          !dshQuestionInstance && (
            <QuestionCard
              expectedHostId={expectedHostId}
              key={`question-${session.id}`}
              session={session}
              fontScale={fontScale}
              onAvailabilityChange={setTerminalQuestionAvailable}
            />
          )
        )}
      </QuestionDock>
    </>
  );

  // W7：配置回执、忙碌与待核对只留在 SessionOptions Sheet；这里不再渲染旧 ModeBar
  // 或把配置提示转发到发送区。子 agent 入口仍保留在 card-dock 外的常驻行。
  const statusRow = (
    <div data-testid="status-row" className="flex shrink-0 flex-wrap items-center gap-2 px-1">
      {/* 2026-10-08 子 agent chip：生命周期
          解耦——mode 视图失败/unsupported 时 chip 仍活，反之亦然（spec §6）。
          finished 不挂载（idle 不拦：claude 后台 agent 可在主会话 idle 时仍在跑）；
          其余状态的空态裁决交给数据（list 为 null/无 running 项 → 不渲染）。
          观察台 T5：chip 改纯展示，名单由上方 subagentList 单一数据源下发
          （拉取不再自持），点击直达详情对话框（§二.4）。 */}
      {session.status !== "finished" && SUBAGENT_DETAIL_SUPPORTED_AGENTS.has(session.agentType) && (
        <SubagentChips
          key={`subagents-${session.id}`}
          list={subagentList}
          onOpenDetail={openSubagent}
        />
      )}
      {session.agentType === "dsh" && (
        <button
          type="button"
          data-testid="open-dsh-console"
          disabled={consoleOpening}
          onClick={() => void openConsole()}
          className="composer-entry shrink-0 disabled:opacity-50"
        >
          <ExternalLink aria-hidden="true" size={12} />
          {i18n.t("mobile.console.open")}
        </button>
      )}
      {session.agentType === "dsh" && consoleError !== null && (
        <span data-testid="dsh-console-error" className="text-xs text-rose-600">
          {consoleError}
        </span>
      )}
      {/* T3（spec §5.1）：弹窗被拦截后的兜底入口——新上下文打开控制台，
            noopener 断开 opener 控制，原页不导航。 */}
      {session.agentType === "dsh" && consoleFallback !== null && (
        <a
          data-testid="dsh-console-fallback"
          href={consoleFallback}
          target="_blank"
          rel="noopener noreferrer"
          className="text-xs text-[var(--tx)] underline underline-offset-2"
        >
          {i18n.t("mobile.console.fallbackLink")}
        </a>
      )}
    </div>
  );

  // ===== 发送区（T7.2 集成，2026-10-25）=====
  // **ZCode 会话挂统一控制面板**，不再挂旧终端 composer：
  // - 旧 composer 的 ZCode 档只是 A5 的只读占位（控制未接上时发送恒禁用），B 包接上
  //   官方连接后由本面板接管写面；旧 `/session-send`、无头 CLI、终端按键对 ZCode
  //   一律不可达（面板只 POST `/m/api/v1/zcode/actions`）；
  // - 阅读链与发送区解耦：面板自己的连接/会话 GET 失败只影响控制区（就地原因），
  //   正文/文件/子 agent 这条既有读取链完全不受影响（本页照常渲染）；
  // - 非 ZCode 会话逐字走原 MessageComposer（零回归）。
  // 两处布局分支（分屏对话列 / 正文列）共用同一份选择逻辑，钥匙前缀互异。
  const composerArea =
    session.agentType === "zcode" ? (
      <ZcodeControlPanel
        key={`zcode-composer-${session.id}`}
        sessionId={session.id}
        sessionLabel={session.title ?? session.projectName}
        projectPath={session.projectPath}
        draftText={effectiveDraftText}
        draftVersion={effectiveDraftVersion}
        onDraftTextChange={effectiveChangeDraftText}
        onClearSubmittedDraft={effectiveClearSubmittedDraft}
        // C07：附件批次与未决发送同归会话工作区（切会话/重挂不丢）；只读态
        // （外部非空批次但无写入口）仍显示但禁上传/禁删/禁发。
        attachments={attachmentsForComposer}
        attachmentStoreIdentity={attachmentStoreIdentity}
        onAttachmentsChange={changeAttachmentsForComposer}
        attachmentsReadOnly={attachmentsReadOnly}
        pendingSend={pendingSendForComposer}
        workspaceSendBinding={sendBinding}
        expectedHostId={expectedHostId}
        onAttentionChange={setConversationAttention}
      />
    ) : (
      <MessageComposer
        expectedHostId={expectedHostId}
        recentUserMessages={recentUserMessages}
        recentUserMessagesTruncated={truncated}
        onRefreshMessages={refreshMessagesNow}
        editDraft={editDraft}
        editDraftKey={editDraftKey}
        onEditDraftConsumed={consumeEditDraft}
        onPreviewAttachment={previewStagedAttachment}
        draftText={effectiveDraftText}
        draftVersion={effectiveDraftVersion}
        onDraftTextChange={effectiveChangeDraftText}
        onClearSubmittedDraft={effectiveClearSubmittedDraft}
        attachments={attachmentsForComposer}
        attachmentVersion={workspaceState.attachmentVersion}
        onAttachmentsChange={changeAttachmentsForComposer}
        onClearSubmittedAttachments={clearSubmittedAttachmentsForComposer}
        attachmentsReadOnly={attachmentsReadOnly}
        pendingSend={pendingSendForComposer}
        sendOutcome={sendOutcomeForComposer}
        onPendingSendChange={changePendingSendForComposer}
        workspaceSendBinding={sendBinding}
        onDraftPresenceChange={setComposerHasDraft}
        key={`composer-${identity}`}
        session={session}
        onQueueChanged={bumpQueue}
        onSendGate={setCodexSendGate}
        onSendInfo={onCodexSendInfo}
        onSendHistoryRefresh={refreshMessagesNow}
        onAttentionChange={setConversationAttention}
        refreshSendInfoSignal={sendInfoTick}
        disableTerminalProbes={appForm}
        allowLocalDraft={appForm}
        codexDisconnected={
          appForm &&
          currentCodexSendInfo?.codexWindowsText?.environment !== "ordinary_native" &&
          codexState !== null &&
          (codexState.stale === true || codexState.availability === "unavailable")
        }
        turnControl={
          appForm &&
          (windowsOrdinaryStop ||
            nqSendInfo === null ||
            effectiveStopEscape?.channel === "narrow_ui_stop" ||
            effectiveStopEscape?.continueChannel === "narrow_ui_continue")
            ? codexTurnControl
            : undefined
        }
        sessionOptionsSlot={
          dshQuestionInstance && (
            <DshSessionSettings
              key={JSON.stringify([dshQuestionInstance, session.id])}
              instanceId={dshQuestionInstance}
              sessionId={session.id}
              refreshTick={refreshTick}
              running={dshTurnControl.running}
              history={dshModelSummary}
              sessionLabel={session.title ?? session.projectName}
            />
          )
        }
        showSessionOptions={!couldBeNative && !dshQuestionInstance}
        onInteractionRoute={handleInteractionRoute}
        conversationTarget={conversationTarget}
        showConversation={nativeConversation}
        nativeProcessFold={nativeProcessFold}
        onNativeSnapshot={handleNativeSnapshot}
        dshTurnControl={session.agentType === "dsh" ? dshTurnControl : undefined}
      />
    );

  const renderCodexMessage = (m: ProjectedMessage): ReactNode => {
    const ctx = artifactContexts.get(m.id);
    const hasArtifacts = (m.artifacts?.length ?? 0) > 0;
    const hasOmittedArtifacts = (m.omittedArtifactCount ?? 0) > 0;
    const hasStructuredCommand = m.kind === "commandExecution" && m.commandExecution !== undefined;
    const isUser = m.role === "user";
    return (
      <div
        data-testid={`codex-msg-${m.id}`}
        data-message-id={m.id}
        data-role={m.role}
        data-kind={m.kind}
        className={`${isUser ? "flex flex-col items-end" : "flex flex-col items-start"} data-[jump-hit=true]:rounded-xl data-[jump-hit=true]:bg-amber-500/10 data-[jump-hit=true]:ring-2 data-[jump-hit=true]:ring-amber-500/70`}
      >
        {m.interactionAnswers?.length || m.interactionAnswer ? (
          <AnswerBubble
            answers={
              m.interactionAnswers?.length
                ? m.interactionAnswers
                : m.interactionAnswer
                  ? [m.interactionAnswer]
                  : []
            }
            messageId={m.id}
          />
        ) : null}
        {!hasStructuredCommand && m.text !== "" && (
          <div
            // UI-4/A4（设计 §1「正文去掉单侧尖角」）：用户短消息用独立浅中性底色的
            // 四圆角气泡；助手长正文与最终回复**平铺在阅读面**（不再套气泡），避免
            // 长文被气泡内边距挤压、也避免与极简过程折叠行混淆。
            className={
              isUser
                ? "max-w-[85%] rounded-2xl bg-[var(--user-bubble-bg)] px-3 py-2 text-[length:var(--read-body,14px)] text-[var(--tx)]"
                : isProcessFoldable(m)
                  ? "max-w-full px-0 py-0 text-[length:var(--read-secondary,13px)] text-[var(--tx)]"
                  : "max-w-full px-0 py-0 text-[length:var(--read-body,14px)] text-[var(--tx)]"
            }
          >
            {m.role === "user" || m.role === "assistant" ? (
              <div className="md-body">{renderMarkdown(m.text, m.id)}</div>
            ) : (
              <div className="whitespace-pre-wrap">{renderLinkifiedText(m.text, m.id)}</div>
            )}
          </div>
        )}
        {!hasStructuredCommand &&
          m.role === "assistant" &&
          !isProcessFoldable(m) &&
          m.text !== "" && (
            <div
              data-testid={`codex-assistant-copy-${m.id}`}
              className="mt-1.5 flex w-full justify-start"
            >
              <CopyButton text={m.text} label={i18n.t("mobile.msgRender.copy")} variant="ghost" />
            </div>
          )}
        {!hasStructuredCommand && isUser && m.text !== "" && (
          <div data-testid={`codex-user-copy-${m.id}`} className="mt-1 flex w-full justify-end">
            <CopyButton text={m.text} label={i18n.t("mobile.msgRender.copy")} variant="ghost" />
          </div>
        )}
        {hasStructuredCommand && m.commandExecution !== undefined && (
          <CommandExecutionCard execution={m.commandExecution} messageId={m.id} />
        )}
        {projectionIsCurrent && (hasArtifacts || hasOmittedArtifacts) && ctx !== undefined && (
          <div className="mt-1 w-full">
            <ProjectedArtifacts
              message={m}
              context={ctx}
              openFile={openFile}
              artifactIdentity={{
                sessionId: session.id,
                agentType: session.agentType,
                hostId: expectedHostId,
              }}
              onArtifactReference={handleArtifactReference}
              images={artifactImages}
              onOpenFilePanel={showFilePanel}
            />
          </div>
        )}
      </div>
    );
  };

  // 消息区（split 布局复用同一份 JSX）
  const historySource = !appForm
    ? null
    : codexProjectionBody
      ? codexState?.contentState === "ready" || codex.loadedMessages.length > 0
        ? codexState?.stale
          ? "snapshot"
          : "ipc"
        : null
      : messages === null
        ? null
        : codexSavedSource === "thread_history"
          ? "sqlite"
          : (codexSavedSource ?? "saved");
  const historySourceCopy = {
    snapshot: "mobile.detail.codexSnapshotSource",
    ipc: "mobile.detail.codexIpcSource",
    sqlite: "mobile.detail.codexSqliteSource",
    rollout: "mobile.detail.codexRolloutSource",
    saved: "mobile.detail.codexHistorySource",
  } as const;
  const messageArea = (
    <>
      {appForm && !formalOnlyHistory && (!codexProjectionBody || codexState?.stale) && (
        <button
          type="button"
          data-testid="codex-sqlite-history-choice"
          onClick={() => {
            setMessagesState(null);
            setShowCodexSqlite((previous) => !previous);
          }}
          className="mb-2 block text-xs text-[var(--mut)] underline"
        >
          {i18n.t(
            showCodexSqlite
              ? "mobile.detail.codexShowDefaultHistory"
              : "mobile.detail.codexShowSqliteHistory"
          )}
        </button>
      )}
      {canChooseCodexDisk && !showCodexSqlite && (
        <button
          type="button"
          data-testid="codex-history-source-choice"
          onClick={() => setPreferCodexDisk((previous) => !previous)}
          className="mb-2 block text-xs text-[var(--mut)] underline"
        >
          {i18n.t(
            preferCodexDisk
              ? "mobile.detail.codexShowLastSnapshot"
              : "mobile.detail.codexShowSavedMessages"
          )}
        </button>
      )}
      {historySource && (
        <p
          data-testid="codex-history-source"
          data-source={historySource}
          className="mb-2 text-xs text-[var(--mut)]"
        >
          {i18n.t(historySourceCopy[historySource])}
        </p>
      )}
      {codexProjectionBody && codexState !== null && (
        <div
          data-testid="codex-projection"
          data-availability={codexState.availability}
          data-stale={codexState.stale ? "true" : "false"}
        >
          {codexState.truncated && (
            <p
              data-testid="codex-projection-truncated"
              className="mb-2 rounded-lg bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-400"
            >
              {i18n.t("mobile.detail.projectionTruncated")}
            </p>
          )}
          {codexState.contentState !== "ready" &&
            (codexState.contentState !== "unsupported" || showUnsupported) && (
              <p
                data-testid="codex-projection-health"
                data-state={codexState.contentState}
                className="mb-2 rounded-lg bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-400"
              >
                {codexState.contentState === "loading"
                  ? i18n.t("mobile.detail.stateLoading")
                  : codexState.contentState === "partial"
                    ? i18n.t("mobile.detail.statePartial")
                    : i18n.t("mobile.detail.stateUnsupported")}
              </p>
            )}
          {codex.loadedMessages.length === 0 &&
          codexState.contentState === "ready" &&
          inbox.pending.length === 0 ? (
            <p className="py-16 text-center text-sm text-[var(--mut)]">
              {i18n.t("mobile.detail.noMessages")}
            </p>
          ) : null}
          <TurnActivityGroup
            sessionId={session.id}
            messages={codex.turnActivity.messages}
            source={codex.turnActivity.source}
            // 所有 pending 都归入同一个持久子树：空窗不搬家、requestKey 不重复，
            // 未归属/降级卡也保持可见并保留跳过/恢复与草稿状态。
            pending={pendingForTimeline}
            // C09：书签/附件定位只给目标；组内先揭示所属折叠段与条目，调用方再滚动。
            reveal={revealTarget}
            // C11：工作区顶栏「过程」快捷键的唯一实现（信号 + 状态回报）。
            batchToggleSignal={processToggleSignal}
            onBatchStateChange={handleCodexBatchState}
            renderBody={renderCodexMessage}
            renderPending={(pending) => {
              const marker = pendingCollapseKey(pending.requestKey, pending.contextToken);
              const collapsed = pendingIsCollapsed(pending.requestKey, pending.contextToken);
              return (
                <div
                  ref={(el) => {
                    if (el && justExpandedMarker.current === marker) {
                      justExpandedMarker.current = null;
                      el.focus();
                    }
                  }}
                  tabIndex={-1}
                >
                  <div hidden={collapsed}>
                    <PendingRequestCard
                      sessionId={session.id}
                      request={pending}
                      writeLocked={codexState.stale}
                      onLocalSkip={
                        pending.kind === "user_input"
                          ? () => pendingSkip(pending.requestKey, pending.contextToken)
                          : undefined
                      }
                    />
                  </div>
                  {collapsed && (
                    <button
                      type="button"
                      data-testid="codex-pending-local-restore"
                      ref={(el) => {
                        if (el && justCollapsedMarker.current === marker) {
                          justCollapsedMarker.current = null;
                          el.focus();
                        }
                      }}
                      onClick={() => {
                        justExpandedMarker.current = marker;
                        pendingRestore(pending.requestKey, pending.contextToken);
                      }}
                      className="flex w-full items-center justify-between rounded-xl border border-[var(--bd)] bg-[var(--cd)] px-3 py-1.5 text-left text-xs text-[var(--mut)]"
                    >
                      <span>{i18n.t("mobile.codex.pending.localRestore")}</span>
                    </button>
                  )}
                </div>
              );
            }}
            className="pb-4"
            testId="codex-turn-activity"
          />
        </div>
      )}
      {/* 总结模式提示行（Bug 8）：仅总结模式且有可折叠过程消息时出现。
          F9（2026-11-12 note §五）：Codex 投影激活时通用消息源被投影取代——
          通用展开/收起控件与通用 ul 同规则隐藏，不得操作隐藏源 */}
      {!nativeConversation &&
        !codexProjectionBody &&
        isSummary &&
        toggleableMessages.length > 0 && (
          <div
            data-testid="summary-banner"
            className="mb-2 flex items-center gap-2 rounded-lg bg-[var(--btnp)]/10 px-3 py-2 text-xs text-[var(--tx)]"
          >
            <span>{i18n.t("mobile.detail.summaryBanner", { count: collapsedCount })}</span>
            <button
              type="button"
              data-testid="summary-process-toggle"
              aria-label={i18n.t(
                allProcessCollapsed ? "mobile.detail.expandAll" : "mobile.detail.collapseAll"
              )}
              title={i18n.t(
                allProcessCollapsed ? "mobile.detail.expandAll" : "mobile.detail.collapseAll"
              )}
              onClick={allProcessCollapsed ? expandAll : collapseAll}
              className="fold-focus ml-auto inline-flex shrink-0 items-center rounded-full bg-[var(--cb)] p-1 text-[var(--mut)]"
            >
              {allProcessCollapsed ? <UnfoldVertical size={14} /> : <FoldVertical size={14} />}
            </button>
          </div>
        )}
      {!nativeConversation && loading && messages === null && (
        <p className="py-16 text-center text-sm text-[var(--mut)]">
          {i18n.t("mobile.detail.loading")}
        </p>
      )}
      {!nativeConversation && error && (
        <div className="py-16 text-center">
          <p data-testid="detail-error" className="mb-3 text-sm text-rose-600 dark:text-rose-400">
            {i18n.t(error.status === 404 ? "mobile.detail.error404" : "mobile.detail.errorGeneric")}
          </p>
          <button
            type="button"
            data-testid="detail-retry"
            onClick={retry}
            className="rounded-full bg-[var(--cb)] px-4 py-1.5 text-sm text-[var(--tx)]"
          >
            {i18n.t("mobile.detail.retry")}
          </button>
        </div>
      )}
      {!nativeConversation &&
        !codexProjectionBody &&
        messages !== null &&
        !error &&
        messages.length === 0 && (
          <p className="py-16 text-center text-sm text-[var(--mut)]">
            {i18n.t("mobile.detail.noMessages")}
          </p>
        )}
      {/* 书签跳转：自动加载中提示（M5 P3-c）与到顶未命中 miss 提示（M3+） */}
      {jumpLoading && (
        <p
          data-testid="bookmark-jump-loading"
          className="mb-2 rounded-lg bg-[var(--btnp)]/10 px-3 py-2 text-xs text-[var(--tx)]"
        >
          {i18n.t("mobile.detail.bookmarkJumpLoading")}
        </p>
      )}
      {bookmarkJumpMiss && !jumpLoading && (
        <p
          data-testid="bookmark-jump-miss"
          className="mb-2 rounded-lg bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-400"
        >
          {i18n.t("mobile.detail.bookmarkJumpMiss")}
        </p>
      )}
      {/* 正文迟迟未挂载或页读取失败 → 独立失败文案，不与「已到最早」混为一谈。 */}
      {bookmarkJumpFailed && (
        <p
          data-testid="bookmark-jump-failed"
          role="status"
          className="mb-2 rounded-lg bg-rose-500/10 px-3 py-2 text-xs text-rose-700 dark:text-rose-400"
        >
          {i18n.t("mobile.detail.bookmarkJumpFailed")}
        </p>
      )}
      {/* 「加载更早消息」置于列表**最上方**（2026-09-16 用户裁决）：语义是
          「往前翻到头再加一段更早的」，与阅读方向一致；此前放在列表末尾，
          与「更早」的空间直觉相反。F9：Codex 投影激活时隐藏（通用消息源
          不在显示面；「跳到最新」仅滚动语义不受影响） */}
      {nativeRoute && !windowScoped && (
        <button
          type="button"
          data-testid="native-history-switch"
          className="mb-2 rounded-full bg-[var(--cb)] px-4 py-1.5 text-xs"
          onClick={() => setShowNativeHistory(nativeConversation)}
        >
          {i18n.t(
            !nativeConversation
              ? "mobile.openCodeNative.messages.current"
              : "mobile.openCodeNative.messages.history"
          )}
        </button>
      )}
      <div ref={setConversationTarget} />
      {!codexProjectionBody && !nativeConversation && hasLoadMore && (
        <div className="pt-1 pb-3 text-center">
          <button
            type="button"
            data-testid="load-more"
            onClick={() => {
              const el = messageAreaRef.current;
              if (el) {
                pendingScrollRef.current = { prevHeight: el.scrollHeight, prevTop: el.scrollTop };
              }
              setLimit((l) => Math.min(l + PAGE_LIMIT, MAX_LIMIT));
            }}
            className="rounded-full bg-[var(--cb)] px-4 py-1.5 text-xs text-[var(--tx)]"
          >
            {i18n.t(loading ? "mobile.detail.loading" : "mobile.detail.loadMore")}
          </button>
        </div>
      )}
      {!nativeConversation && !codexProjectionBody && messages !== null && messages.length > 0 && (
        <ul className="space-y-2 pb-4">
          {messages.map((m, index) => {
            const stableKey = messageKeys[index] ?? `seq:${m.seq}`;
            const collapsed = isCollapsed(m, stableKey);
            const toggleable = isToggleable(m);
            const isUser = m.kind === "user";
            const msgBookmark = bookmarkByAnchor.get(messageAnchor(m));
            const renderMedia = (item: DshMediaReference) => (
              <DshInlineMedia
                key={JSON.stringify([session.dshInstanceId, session.id, item.refId])}
                media={item}
                instanceId={session.dshInstanceId}
                sessionId={session.id}
                onOpen={() => openDshMedia(item)}
              />
            );
            const dshMedia = session.agentType === "dsh" ? (m.media ?? []) : [];
            // 交付件是阅读入口，不属于可折叠的工具参数或执行过程。
            const isDelivery = (item: DshMediaReference) =>
              toggleable &&
              m.kind === "tool-call" &&
              m.toolName === "present" &&
              item.kind === "file";
            const deliveries = dshMedia.filter(isDelivery);
            const inlineMedia = dshMedia.filter((item) => !isDelivery(item));
            const mediaByRef = new Map(inlineMedia.map((media) => [media.refId, media]));
            const body = !inlineMedia.length ? (
              renderGenericBody(m, stableKey)
            ) : m.blocks?.length ? (
              <div>
                {m.blocks.map((block, index) => {
                  if (block.kind === "text")
                    return (
                      <div key={index} className="whitespace-pre-wrap">
                        {renderLinkifiedText(block.text)}
                      </div>
                    );
                  if (block.kind !== "media") return null;
                  const item = mediaByRef.get(block.refId);
                  return item ? renderMedia(item) : null;
                })}
              </div>
            ) : (
              <>
                {renderGenericBody(m, stableKey)}
                {inlineMedia.map(renderMedia)}
              </>
            );
            return (
              <li
                key={stableKey}
                data-message-id={stableKey}
                data-testid={`msg-${m.seq}`}
                data-kind={m.kind}
                data-seq={m.seq}
                className={
                  isUser ? "relative flex flex-col items-end" : "relative flex flex-col items-start"
                }
              >
                {/* 书签角标（M3+）：该消息命中书签时在气泡左上显示色点 */}
                {msgBookmark && (
                  <span
                    data-testid={`msg-bookmark-${m.seq}`}
                    title={i18n.t("mobile.detail.bookmarkTitle", {
                      preview: msgBookmark.preview,
                    })}
                    className="absolute -top-1 -left-1 h-2.5 w-2.5 rounded-full ring-2 ring-[var(--pg)]"
                    style={{ backgroundColor: msgBookmark.color }}
                  />
                )}
                <div
                  className={
                    isUser
                      ? "max-w-[85%] rounded-2xl bg-[var(--user-bubble-bg)] px-3 py-2 text-[length:var(--read-body,14px)] text-[var(--tx)]"
                      : "w-full"
                  }
                >
                  {toggleable ? (
                    <>
                      <button
                        type="button"
                        data-testid={`msg-${m.seq}-toggle`}
                        aria-expanded={!collapsed}
                        onClick={() => toggleCollapsed(m, stableKey)}
                        className="fold-row-minimal"
                      >
                        {collapsed ? <ChevronRight size={13} /> : <ChevronDown size={13} />}
                        <span className="truncate">{collapsedLabel(m)}</span>
                      </button>
                      {!collapsed && (
                        <div className="fold-body-minimal" data-msg-body={m.seq}>
                          {body}
                        </div>
                      )}
                    </>
                  ) : (
                    body
                  )}
                  {deliveries.map(renderMedia)}
                </div>
                {isUser && m.content !== "" && (
                  <div
                    data-testid={`user-message-copy-${m.seq}`}
                    className="mt-1 flex w-full justify-end"
                  >
                    <CopyButton
                      text={m.content}
                      label={i18n.t("mobile.msgRender.copy")}
                      variant="ghost"
                    />
                  </div>
                )}
              </li>
            );
          })}
        </ul>
      )}
    </>
  );

  // ===== 预览区 sheet 化（T1，2026-10-09）=====
  // 子 Agent sheet 钮的挂载门（决策 7）：名单为 null/空 → 钮不渲染（sheet 不可达）
  const subagentsShown = subagentList !== null && subagentList.length > 0;
  // 顶栏「子 Agent」钮的运行数徽标（n = running 数，非总数）
  const runningCount = subagentList?.filter((s) => s.status === "running").length ?? 0;
  // 当前选中的子 agent（subagents sheet 二级详情在显；null = 看板态/文件选中）。
  // 先解出裸 id：闭包（.find 回调）里 TS 不保留 preview.open 的属性路径收窄
  const subagentDetailId = preview?.open.kind === "subagent" ? preview.open.id : null;
  // Task 7：当前打开文件路径（闭包里 TS 不保留 preview.open 的属性路径收窄）
  const openFilePath = preview?.open.kind === "file" ? preview.open.path : null;

  // T05：原预览目标已失效的可见原因（回退到文件列表后显示；可手动关闭）。
  // 文案走 i18n；面板本体已回到 files sheet 看板态，用户可直接选当前会话的文件。
  const previewStaleBanner = previewStale ? (
    <div
      data-testid="preview-stale-notice"
      role="status"
      className="flex shrink-0 items-center gap-2 border-b border-amber-500/30 bg-amber-500/10 px-3 py-1.5 text-xs text-amber-700 dark:text-amber-300"
    >
      <span className="min-w-0 flex-1">{i18n.t("mobile.detail.previewStaleTarget")}</span>
      <button
        type="button"
        data-testid="preview-stale-dismiss"
        onClick={() => setPreviewStale(false)}
        className="shrink-0 rounded-full bg-[var(--cb)] px-2 py-0.5 text-[var(--tx)]"
      >
        {i18n.t("mobile.detail.previewStaleDismiss")}
      </button>
    </div>
  ) : null;

  // 顶栏 sheet bar（审查 S5 唯一实例裁决）：sheet 两钮 + 布局切换器 + 关闭。
  // 原 FilePanel / FilePreview / SubagentDetail 内部的切换器/关闭钮全部不再渲染。
  // split/split-h 时位于预览窗格顶部、fullscreen 时位于浮层顶部——同一份 JSX
  // 两处落点，任一时刻只渲染一处（唯一实例不变）
  const sheetBar = preview ? (
    <div
      data-testid="sheet-bar"
      className="flex shrink-0 items-center gap-2 border-b border-[var(--cb)] bg-[var(--cbg)] px-3 py-2"
    >
      {/* F10：选中态统一走 T01 共享 .ui-tab（aria-pressed 驱动 --selected 浅底 +
          --accent-edge 实边 + inset 底部高亮），不再硬编码实底紫色胶囊；
          未选中保持透明中性底，随皮肤语义色。 */}
      <button
        type="button"
        data-testid="sheet-tab-files"
        aria-pressed={preview.sheet === "files"}
        onClick={() => switchSheet("files")}
        className="ui-tab shrink-0"
      >
        {i18n.t("mobile.detail.tabFiles")}
      </button>
      {subagentsShown && (
        <button
          type="button"
          data-testid="sheet-tab-subagents"
          aria-pressed={preview.sheet === "subagents"}
          onClick={() => switchSheet("subagents")}
          className="ui-tab shrink-0"
        >
          {i18n.t("mobile.detail.tabSubagents", { count: runningCount })}
        </button>
      )}
      {/* 布局切换器：仅「文件」sheet 显示——子 Agent sheet 是两层级导航（清单 →
          详情），无分屏布局可切（2026-10-09 用户裁决）；关闭钮两 sheet 恒有。
          T06：工作区外壳模式下分屏/全屏动作已归入顶栏统一布局控件，此处不再渲染
          第二套切换器（避免同一状态两个入口给出矛盾反馈）。 */}
      <span className="ml-auto flex shrink-0 items-center gap-1">
        {preview.sheet === "files" && presentation === undefined && (
          <PreviewModeSwitcher
            mode={preview.mode}
            onChange={changePreviewMode}
            testIdPrefix="preview-toggle"
          />
        )}
        <button
          type="button"
          data-testid="preview-close"
          aria-label={i18n.t("mobile.detail.closePreview")}
          onClick={closePreview}
          className="shrink-0 rounded-full p-1 text-[var(--mut)] hover:bg-[var(--cb)] dark:hover:bg-[var(--btnp)]"
        >
          <X size={16} />
        </button>
      </span>
    </div>
  ) : null;

  // sheet 看板（左栏）：文件面板 / 子 Agent 清单（分屏主从布局下选中卡高亮）
  const dshFileMedia = (() => {
    if (session.agentType !== "dsh") return [];
    const references = new Map<string, DshMediaReference>();
    for (const item of fileMedia) references.set(item.refId, item);
    for (const message of messages ?? []) {
      for (const item of message.media ?? []) references.set(item.refId, item);
    }
    return [...references.values()];
  })();
  const sheetBoard = preview ? (
    preview.sheet === "files" ? (
      <FilePanel
        entries={fileView}
        media={dshFileMedia}
        onOpenMedia={(item) => openDshMedia(item, true)}
        truncated={fileResultCurrent && fileTruncated}
        scope={fileScope}
        loading={fileLoading}
        onScopeChange={setFileScope}
        onOpenFile={openFileFromList}
        onLocate={codexProjectionActive ? locateFromPanel : undefined}
        fontScale={fontScale}
      />
    ) : subagentsShown ? (
      <div data-font-scale={fontScale} className="min-h-0 flex-1 overflow-y-auto px-3 py-2">
        <SubagentList
          list={subagentList}
          onOpen={openSubagentFromList}
          selectedId={subagentDetailId}
        />
      </div>
    ) : (
      <p
        data-testid="subagent-board-empty"
        className="flex-1 py-12 text-center text-sm text-[var(--mut)]"
      >
        {i18n.t("mobile.detail.noSubagents")}
      </p>
    )
  ) : null;

  // sheet 二级内容（右栏）：文件预览 / 子 agent 详情 / 空态提示
  const sheetContent =
    preview && previewOwnerCurrent ? (
      preview.open.kind === "file" ? (
        <FilePreview
          session={session}
          filePath={preview.open.path}
          mediaRefId={preview.open.mediaRefId}
          stagedAttachmentId={preview.open.stagedAttachmentId}
          windowIdentity={session.windowIdentity}
          expectedHostId={scopedFiles ? fileHost : undefined}
          expectedBinding={fileBinding}
          onFileRejected={scopedFiles ? rejectFileRead : undefined}
          windowReadEpoch={scopedFiles ? windowReadEpoch : undefined}
          fragment={
            previewAddress?.path === preview.open.path ? previewAddress.fragment : undefined
          }
          address={previewAddress?.path === preview.open.path ? previewAddress : undefined}
          mode={preview.mode}
          fontScale={fontScale}
          openFrom={preview.openFrom}
          refreshKey={preview.openSeq}
          onBack={preview.backToList ? backToBoard : undefined}
          // C13 / I8：去掉 `codexProjectionActive` 门——通用会话也必须有 Locate
          // （评审指出的「通用详情未挂载 Locate」）。闭包里用收窄后的 openFilePath。
          onLocate={
            (preview.pairingEpoch === undefined || preview.pairingEpoch === sessionPairingEpoch) &&
            (!expectedHostId || currentConfirmedHostId().trim() === expectedHostId.trim()) &&
            (!previewAddress ||
              (previewAddress.sessionId === session.id &&
                previewAddress.agentType === session.agentType &&
                previewAddress.path === preview.open.path &&
                (!previewAddress.hostId ||
                  previewAddress.hostId.trim() === currentConfirmedHostId().trim())))
              ? (address) => {
                  if (openFilePath !== null) locateFileInMessages(openFilePath, address);
                }
              : undefined
          }
        />
      ) : subagentDetailId !== null ? (
        <SubagentDetail
          expectedHostId={expectedHostId}
          key={`subagent-detail-${session.id}-${subagentDetailId}`}
          session={session}
          subagentId={subagentDetailId}
          subagentName={subagentList?.find((s) => s.id === subagentDetailId)?.name ?? null}
          statusUnknown={subagentList?.find((s) => s.id === subagentDetailId)?.status === "unknown"}
          running={subagentList?.find((s) => s.id === subagentDetailId)?.status === "running"}
          onBack={preview.backToList ? backToBoard : undefined}
          openFile={openFile}
          fontScale={fontScale}
        />
      ) : (
        <div
          data-testid="preview-empty"
          className="flex h-full items-center justify-center px-4 text-sm text-[var(--mut)]"
        >
          {i18n.t("mobile.detail.selectLeft")}
        </div>
      )
    ) : null;

  // 对话栏内容：legacy 的 chat / split 分支与 T06 外壳共用同一份 JSX。
  // 外壳模式下对话子树**始终挂载**（hidden 只切可见性）——布局切换不重建
  // MessageScrollArea，T05 的滚动位置与草稿 DOM 不被分支交换吞掉。
  const conversationContent = (
    <div data-testid="codex-dock-cards" className="conversation-stack">
      {bookmarkBar}
      {fileRejected && fileError && (!filePanelOpen || presentation?.detail === false) && (
        <p role="status">{i18n.t(fileError)}</p>
      )}
      {/* Task 7 定位状态条（搜索/命中/未命中/失败；失败可重试、可返回原预览） */}
      {jumpBanner}
      {scopedFiles && jumpReturnPreview && (
        <button
          type="button"
          data-testid="artifact-jump-return-preview"
          onClick={returnToJumpPreview}
        >
          {i18n.t("mobile.artifacts.locate.returnPreview")}
        </button>
      )}
      {scopedFiles && nativeLocateMiss && (!preview || presentation?.detail === false) && (
        <p role="status">{i18n.t("mobile.preview.errNativeLocate")}</p>
      )}
      {/* 审批/问答/模式三卡 2026-10-04 起停靠在消息区下方（cardDock）——
          原「消息区上方」挂载位置连同挂载门语义注释一并迁移至 cardDock 定义处 */}
      <MessageScrollArea
        fontScale={fontScale}
        showJump={showJump}
        showJumpTop={showJumpTop}
        onScroll={handleAreaScroll}
        onJump={jumpToLatest}
        onJumpTop={jumpToTop}
        ref={messageAreaRef}
      >
        {messageArea}
      </MessageScrollArea>
      {dshQuestionInstance && (
        <div className="shrink-0 px-3" data-font-scale={fontScale}>
          {dshQuestionCard}
          {dshApprovalCard}
        </div>
      )}
      {cardDock}
      {/* F09 修复轮 3：状态行是 composer 上方独立常驻行，**不在 card-dock 的滚动
          容器内**（360 实测问答卡会把状态行挤出 max-h 35dvh 可视区并裁切提示）。 */}
      {dockMounted && statusRow}
      {/* 发送输入区（M7 Task 7，W4）：**全布局态挂载**（正文 / split / split-h，
          2026-09-19 用户裁决）——分屏时对话列同样可发消息；
          send-info 拉取失败时组件自静默，不影响对话渲染；钥匙口径同上。
          T7.2：ZCode 会话改挂统一控制面板（composerArea 的选择逻辑见其定义处）；
          非 ZCode 会话的 composer 不再接收 agentType（ZCode 分支已删除）。 */}
      {composerArea}
    </div>
  );

  /** 详情栏内容（预览未打开时为 null）。外壳与 legacy 分屏/全屏共用同一份结构：
   *  顶栏 sheet bar + 两层级导航（看板 ↔ 内容）。 */
  const detailShell =
    preview === null ? null : (
      <div
        data-testid="preview-shell"
        data-sheet={preview.sheet}
        data-open={preview.open.kind}
        data-mode={preview.mode}
        className="flex h-full min-h-0 flex-col"
      >
        {/* 顶栏 sheet bar（唯一实例：sheet 钮 + [legacy 布局切换器] + 关闭）。
            T06 外壳模式不渲染切换器——分屏/全屏动作归顶栏统一布局控件。 */}
        {sheetBar}
        {previewStaleBanner}
        {scopedPreview &&
          !fileOwnerCurrent &&
          currentNative === null &&
          !fileUnavailable &&
          !fileRejected && (
            <div role="status" className="px-3 py-2 text-sm">
              <p>{i18n.t("mobile.preview.verifyOriginal")}</p>
              <button type="button" onClick={backToBoard}>
                {i18n.t("mobile.preview.backToList")}
              </button>
            </div>
          )}
        {nativeLocateMiss && presentation?.detail !== false && (
          <p role="status">{i18n.t("mobile.preview.errNativeLocate")}</p>
        )}
        {preview.sheet === "files" && fileError && (
          <p role="status" className="px-3 py-2 text-sm">
            {i18n.t(fileError)}
          </p>
        )}
        {/* 两层级导航（两个 sheet 同构）：open=none → 看板（一级）；
            open 命中 → 详情/预览（二级），页头返回钮回看板 */}
        {preview.open.kind === "none" ? (
          <div data-testid="sheet-board" className="flex min-h-0 min-w-0 flex-1 flex-col">
            {sheetBoard}
          </div>
        ) : (
          <div data-testid="sheet-content" className="flex min-h-0 min-w-0 flex-1 flex-col">
            {sheetContent}
          </div>
        )}
      </div>
    );

  const shellBoth = presentation !== undefined && presentation.conversation && presentation.detail;

  return (
    <OpenCodeWindowDetachedContext.Provider
      value={{
        windowDetached,
        windowReadEpoch,
        fileRejected,
        onFileRejected: scopedFiles ? rejectFileRead : undefined,
        onFileReadBlocked: scopedFiles ? reportFileReadBlocked : undefined,
        fileBody:
          scopedFiles && !fileUnavailable && currentNative
            ? { view: currentNative, render: renderBody }
            : undefined,
        onWindowIdentityChanged,
        manualRefreshRef:
          session.agentType === "opencode" && session.windowIdentity?.trim()
            ? nativeWindowRefresh
            : undefined,
      }}
    >
      <div
        data-viewport={viewportKind}
        data-testid="session-detail"
        data-presentation={presentation === undefined ? "standalone" : "workspace"}
        className={
          presentation === undefined
            ? "flex h-dvh flex-col bg-[var(--pg)] text-[var(--tx)]"
            : "flex h-full min-h-0 flex-col bg-[var(--pg)] text-[var(--tx)]"
        }
      >
        {/* C11：工作区外壳下对话顶栏由 App 统一持有（返回/标题/状态/分栏/过程/⋯），
          本页不再挂第二行工具条；独立渲染路径保留既有页头。 */}
        {presentation === undefined && (
          <header className="flex shrink-0 items-center gap-2 border-b border-[var(--cb)] px-3 py-2">
            {/* 独立路径：页头返回 + 会话身份（既有行为）；外壳路径：返回与身份在
            工作区顶栏，详情页头只保留工具，避免 320px 双行顶栏挤压操作区 */}
            {presentation === undefined ? (
              <>
                <button
                  type="button"
                  data-testid="detail-back"
                  aria-label={i18n.t("mobile.detail.backToBoard")}
                  onClick={handleBack}
                  className="shrink-0 rounded-full p-1 text-[var(--mut)] hover:bg-[var(--cb)] dark:hover:bg-[var(--btnp)]"
                >
                  <ArrowLeft size={18} />
                </button>
                <span className="min-w-0 flex-1">
                  <span className="block truncate text-sm font-semibold text-[var(--tx)]">
                    {headerProjectName ||
                      (windowScoped && i18n.t("mobile.status.windowLabel", { pid: session.pid }))}
                  </span>
                  <span className="block truncate text-xs text-[var(--mut)]">
                    {i18n.t(TOOL_LABEL_KEYS[session.agentType])}
                    {windowStatusUnknown ? ` · ${i18n.t("mobile.status.windowUnknown")}` : ""}
                    {headerTitle ? ` · ${headerTitle}` : ""}
                  </span>
                </span>
              </>
            ) : (
              <span className="min-w-0 flex-1" />
            )}
            {/* 状态点（与看板卡片同语义：waiting 附加呼吸动画） */}
            <span
              className={`inline-block h-2.5 w-2.5 shrink-0 rounded-full ${windowStatusUnknown ? "bg-[var(--mut)]" : STATUS_DOT_COLOR[headerStatus]} ${
                headerStatus === "waiting" ? "animate-pulse" : ""
              }`}
            />
            {/* 独立渲染路径（无工作区顶栏）保留过程一键折叠；工作区外壳由 App 顶栏
            process-toggle 承担唯一入口（C11：不重复挂第二份过程开关）。 */}
            {!codexProjectionActive &&
              (nativeConversation ? processAvailable : toggleableMessages.length > 0) && (
                <button
                  type="button"
                  data-testid="process-collapse-toggle"
                  aria-label={i18n.t(
                    allProcessCollapsed
                      ? "mobile.bookmark.processExpandAria"
                      : "mobile.bookmark.processCollapseAria"
                  )}
                  aria-pressed={!allProcessCollapsed}
                  title={i18n.t(
                    allProcessCollapsed
                      ? "mobile.bookmark.processExpandTitle"
                      : "mobile.bookmark.processCollapseTitle"
                  )}
                  onClick={
                    nativeConversation
                      ? nativeProcessToggle?.onToggle
                      : allProcessCollapsed
                        ? expandAll
                        : collapseAll
                  }
                  className="shrink-0 rounded-full p-1 text-[var(--mut)] hover:bg-[var(--cb)] dark:hover:bg-[var(--btnp)]"
                >
                  {allProcessCollapsed ? <UnfoldVertical size={16} /> : <FoldVertical size={16} />}
                </button>
              )}
            {/* 文件面板入口（M3+；ZCode 式排版，2026-09-16 用户裁决）：页头恒可见
            （不依赖预览是否打开）；开启态高亮 + tooltip 随状态切换 + 再点收回 */}
            <button
              type="button"
              data-testid="file-panel-button"
              aria-label={i18n.t("mobile.detail.filePanel")}
              aria-pressed={panelOpen}
              title={i18n.t(
                panelOpen ? "mobile.detail.collapseFilePanel" : "mobile.detail.openFilePanel"
              )}
              onClick={togglePanel}
              className={`shrink-0 rounded-full p-1 ${
                panelOpen
                  ? "bg-[var(--cb)] text-[var(--tx)]"
                  : "text-[var(--mut)] hover:bg-[var(--cb)] dark:hover:bg-[var(--btnp)]"
              }`}
            >
              <PanelLeft size={16} />
            </button>
            {/* 字号只归远程设置（UI-3）：独立渲染分支也不挂第二套字号入口。 */}
            {/* 布局切换器唯一实例已上收顶栏 sheet bar（T1 审查 S5 裁决：预览区 sheet 化后
            顶栏持有唯一切换器/关闭钮，预览页头不再各自挂载） */}
            <button
              type="button"
              data-testid="detail-refresh"
              aria-label={i18n.t("mobile.detail.refresh")}
              onClick={manualRefresh}
              className="shrink-0 rounded-full p-1 text-[var(--mut)] hover:bg-[var(--cb)] dark:hover:bg-[var(--btnp)]"
            >
              <RotateCw size={15} />
            </button>
          </header>
        )}

        {presentation !== undefined ? (
          /* ===== T06 工作区外壳：乙/丙两栏由 App 决定可见性与排列 =====
           - 乙子树始终挂载（hidden 只切可见性），布局切换不丢滚动/草稿；
           - 丙子树在预览打开时始终挂载（隐藏时仍是同一 FilePreview 实例，
             再显示恢复原文件/子代理与内部阅读位置）；
           - 全屏阅读不另建 React 子树：丙栏自身改为 fixed 覆盖工作区（顶部留出
             工作区顶栏，布局控件始终可达），因此不会重建阅读内容。 */
          <div
            ref={splitRef}
            data-testid="workspace-panes"
            data-arrangement="side"
            className="flex min-h-0 flex-1 flex-row"
          >
            <div
              data-testid="pane-conversation"
              hidden={!presentation.conversation}
              className="surface-conversation flex min-h-0 min-w-0 flex-1 flex-col"
            >
              {conversationContent}
            </div>
            {shellBoth && (
              <SplitHandle
                orientation="horizontal"
                ratio={fileRatio}
                onRatioChange={setFileRatio}
                containerRef={splitRef}
              />
            )}
            <div
              data-testid="pane-detail"
              hidden={!presentation.detail}
              className={`surface-detail flex min-h-0 min-w-0 flex-col overflow-hidden ${
                shellBoth ? "shrink-0" : "flex-1"
              }`}
              style={shellBoth ? { width: `${fileRatio * 100}%` } : undefined}
            >
              {detailShell}
            </div>
          </div>
        ) : preview?.mode === "split" || preview?.mode === "split-h" ? (
          <div
            ref={splitRef}
            data-testid="split-container"
            data-split={preview.mode}
            className={`flex min-h-0 flex-1 ${preview.mode === "split-h" ? "flex-row" : "flex-col"}`}
          >
            {/* 对话列：分屏 = 对话列 + 文件列的并列布局，**对话列须保有完整对话能力**
              （2026-09-19 用户裁决）——审批红卡与发送输入框在本分支同样挂载。
              原实现把两者排除在分屏外（仅正文视图挂载），致分屏看文件时无法发消息、
              看不到待审批红卡；该行为无设计依据、系实现越权，已修。
              红卡刷新机制、组件钥匙口径与下方正文分支一致（见该分支注释）。
              **竖屏换位（2026-09-20 用户裁决）**：split 视觉顺序 = 文件在上、对话在下
              （输入框贴底，竖屏顺手）；用 CSS order 视觉换位而非调 DOM 顺序——
              DOM/a11y 顺序与 split-h 保持一致（对话优先）。minHeight = 对话列
              最小高度保护（防 composer 压没消息区），与文件栏 maxHeight 同源常量 */}
            <div
              className={`flex min-h-0 min-w-0 flex-1 flex-col ${
                preview.mode === "split" ? "order-3" : ""
              }`}
              style={
                preview.mode === "split" ? { minHeight: SPLIT_CONVERSATION_MIN_PX } : undefined
              }
            >
              {conversationContent}
            </div>
            <SplitHandle
              orientation={preview.mode === "split-h" ? "horizontal" : "vertical"}
              ratio={fileRatio}
              onRatioChange={setFileRatio}
              containerRef={splitRef}
              ratioPane={preview.mode === "split" ? "before" : "after"}
              className={preview.mode === "split" ? "order-2" : ""}
            />
            <div
              data-testid="split-file-pane"
              className={`shrink-0 overflow-hidden ${preview.mode === "split" ? "order-1" : ""}`}
              style={
                preview.mode === "split-h"
                  ? { width: `${fileRatio * 100}%` }
                  : {
                      height: `${fileRatio * 100}%`,
                      maxHeight: `calc(100% - ${SPLIT_CONVERSATION_MIN_PX}px)`,
                    }
              }
            >
              {detailShell}
            </div>
          </div>
        ) : (
          <div className="flex min-h-0 flex-1 flex-col">{conversationContent}</div>
        )}

        {/* legacy fullscreen = 全屏浮层（覆盖对话，关闭回到原位——sheet 状态由本组件
          持有）。T06 外壳模式由 pane-detail 的 fixed 样式承担，不重复挂载 */}
        {presentation === undefined && preview?.mode === "fullscreen" && (
          <div className="fixed inset-0 z-50 flex flex-col bg-[var(--cbg)]">{detailShell}</div>
        )}
      </div>
    </OpenCodeWindowDetachedContext.Provider>
  );
}
