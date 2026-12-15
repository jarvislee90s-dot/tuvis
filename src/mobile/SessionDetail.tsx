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
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { ReactNode, Ref } from "react";
import type { PublicNativeView } from "./opencodeNativeApi";
import {
  ArrowDownToLine,
  ArrowLeft,
  ArrowUpToLine,
  ChevronDown,
  ChevronRight,
  ExternalLink,
  PanelLeft,
  RotateCw,
  X,
} from "lucide-react";
import i18n from "@/i18n";
import ApproveCard from "./ApproveCard";
import PlanFeedbackBar from "./PlanFeedbackBar";
import { collapsedLabel, isProcessKind, nativeProcessKeys } from "./message-fold";
import { useMessageRenderers } from "./message-render";
import ModeBar from "./ModeBar";
import SubagentChips from "./SubagentChips";
import SubagentDetail from "./SubagentDetail";
import SubagentList from "./SubagentList";
import QuestionCard from "./QuestionCard";
import DshSessionSettings from "./DshSessionSettings";
import { useDshTurnControl } from "./useDshTurnControl";
import { useDshSessionQuestions } from "./DshSessionQuestions";
// Codex Desktop IPC：原生投影接管内容源与交互卡（Codex APP 会话）
import CodexQueuePanel from "./CodexQueuePanel";
import PendingRequestCard, { CodexAvailabilityBanner } from "./PendingRequestCard";
import AsyncQuestionGroupCard from "./AsyncQuestionGroupCard";
import CodexOperationToolbar from "./CodexOperationToolbar";
import CodexAdaptSheet from "./CodexAdaptSheet";
import { codexAxStatusCopy } from "./codex-ax-status";
import {
  windowsCodexTextDiagnosticCopy,
  windowsCodexTextEnvironmentCopy,
  windowsCodexTextPresentationCopy,
  windowsCodexTextPreferenceCopy,
  windowsCodexTextReasonCopy,
} from "@/lib/codex-windows-text-status";
import QuestionSkipControls from "./QuestionSkipControls";
import {
  fetchCodexAdaptStatus,
  updateCodexAdaptSettings,
  type CodexAsyncQuestionView,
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
import useArtifactJump, {
  ARTIFACT_JUMP_MAX_PAGES,
  type ArtifactJumpFailure,
  type ArtifactJumpHit,
  type ArtifactJumpState,
} from "./useArtifactJump";
import { buildArtifactFileView, type ArtifactJumpTarget } from "./artifact-links";
import { boundedCodexHistoryWindow } from "./codex-history";
import BookmarkBar from "./BookmarkBar";
import FilePanel, { type FilePanelEntry } from "./FilePanel";
import FilePreview from "./FilePreview";
import MessageComposer, {
  digestUiaText,
  uiaRecoveryKey,
  uiaScopeConflicts,
  desktopUiaStatusCopy,
  type ComposerAttachment,
  type ComposerDraftRequest,
} from "./MessageComposer";
import ZcodeControlPanel from "./ZcodeControlPanel";
// T05：页面共享停止控制器（composer 主按钮/紧凑入口与队列面板打断共用同一实例）
import { useCodexTurnControl } from "./useCodexTurnControl";
import DshInlineMedia from "./DshInlineMedia";
import type { DshMediaReference, DshModelSummary, SendInfo } from "./api";
import PreviewModeSwitcher, { type PreviewMode } from "./PreviewModeSwitcher";
import SplitHandle from "./SplitHandle";
import {
  ApiError,
  consoleEntryErrorCopy,
  fetchSessionFiles,
  fetchSessionMessages,
  fetchSessionSubagents,
  type SessionFileEntry,
  type SessionMessage,
  type SubagentView,
  fetchConsoleEntry,
} from "./api";
import { STATUS_DOT_COLOR, TOOL_LABEL_KEYS } from "./board-logic";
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

export type SessionComposerDraftMap = Record<string, { text: string; revision: number }>;
export type SessionEditDraftMap = Record<string, ComposerDraftRequest[]>;
/** Task3：按会话键持有的「只入队」约束（与草稿同标签页范围，不跨刷新持久化）。 */
export type SessionQueueOnlyMap = Record<string, boolean>;

interface SessionDetailProps {
  /** 完整会话对象（Task 8 裁决：详情页需要 status 判定自动折叠、projectName 页头、
   *  agentType；比传 id+agentType 再反查简单） */
  session: Session;
  /** 返回看板 */
  onBack: () => void;
  /** P1-LOCAL-DRAFT：同标签页返回看板再进入时保留按会话隔离的本地草稿与队列回填稿。 */
  composerDrafts?: SessionComposerDraftMap;
  onComposerDraftsChange?: import("react").Dispatch<
    import("react").SetStateAction<SessionComposerDraftMap>
  >;
  /** UIA 未决锚同代判定：草稿宿主代际（App 每次挂载生成，刷新即不同）。 */
  draftHostEpoch?: string;
  editDrafts?: SessionEditDraftMap;
  onEditDraftsChange?: import("react").Dispatch<
    import("react").SetStateAction<SessionEditDraftMap>
  >;
  isEditDraftConsumed?: (sessionKey: string, actionId: string) => boolean;
  onEditDraftConsumed?: (sessionKey: string, actionId: string) => void;
  queueOnlyDrafts?: SessionQueueOnlyMap;
  onQueueOnlyDraftsChange?: import("react").Dispatch<
    import("react").SetStateAction<SessionQueueOnlyMap>
  >;
}

/** 预览区状态（T1 sheet 化，2026-10-09：原 list/file/subagent 三形联合的等价重构
 *  ——三形收敛为「看板 sheet + sheet 内选中态」）：
 *  - sheet：当前看板（文件 / 子 Agent 两看板平级，顶栏 sheet 钮切换）；
 *  - open：sheet 内选中态——none = 看板态；file = 单文件预览（files sheet 的二级）；
 *    subagent = 子 agent 详情（subagents sheet 的二级，活跃=实时预览自动刷新 /
 *    不活跃=定格快照）；
 *  - mode：预览布局三态（唯一切换器在顶栏 sheet bar，S5 裁决）；
 *  - backToList：open 项来源标记（从看板进入 → 内容页头显示返回按钮，
 *    从消息正文链接 / chip 直达进入 → 无返回按钮，既有行为不变） */
type PreviewState = {
  sheet: "files" | "subagents";
  open:
    | { kind: "none" }
    | { kind: "file"; path: string; mediaRefId?: string; stagedAttachmentId?: string }
    | { kind: "subagent"; id: string };
  mode: PreviewMode;
  backToList: boolean;
  /** 显式打开计数（Task 6）：每次用户显式打开文件 +1，作为 FilePreview 的刷新键
   *  ——同一路径内容已变、预览仍开着时再点一次也会重读当前文件。宽窄屏/布局切换
   *  不是新的打开，不递增。 */
  openSeq: number;
};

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

/** 面板默认追溯档位（首屏数据源，与详情页默认 limit 同标尺） */
const FILE_DEFAULT_SCOPE = 200;

/** 字号档位（2026-09-16 用户裁决）：只作用于消息正文与文件预览内容，
 *  UI 与页头不受影响（mobile.css 的 [data-font-scale] 变量覆写） */
const FONT_SCALES = [0.5, 0.75, 1, 1.25] as const;

/** 拉取失败态：status=null 表示网络层异常（无 HTTP 状态可读） */
interface LoadError {
  status: number | null;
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
  let found: HTMLElement | null = null;
  for (const el of messageEl.querySelectorAll<HTMLElement>(`[${attribute}]`)) {
    if (el.getAttribute(attribute) === value) found = el;
  }
  return found;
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
    <div className="relative min-h-0 min-w-0 flex-1">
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

interface UiaHistoryObservation {
  actionId: string;
  ipcGeneration: string | null;
  textDigest?: string;
}

function parseUiaHistoryObservation(raw: string | null): UiaHistoryObservation | null {
  if (!raw) return null;
  try {
    if (!raw.startsWith("{")) return { actionId: raw, ipcGeneration: null };
    const marker = JSON.parse(raw) as Partial<UiaHistoryObservation>;
    return typeof marker.actionId === "string" &&
      (typeof marker.ipcGeneration === "string" || marker.ipcGeneration === null)
      ? {
          actionId: marker.actionId,
          ipcGeneration: marker.ipcGeneration,
          textDigest: typeof marker.textDigest === "string" ? marker.textDigest : undefined,
        }
      : null;
  } catch {
    return null;
  }
}

function readUiaHistoryObservations(key: string | null): UiaHistoryObservation[] {
  if (!key) return [];
  try {
    const prefix = `${key}:observed:`;
    const byAction = new Map<string, UiaHistoryObservation>();
    const legacy = parseUiaHistoryObservation(localStorage.getItem(`${key}:observed`));
    if (legacy) byAction.set(legacy.actionId, legacy);
    for (let index = 0; index < localStorage.length; index++) {
      const storageKey = localStorage.key(index);
      if (!storageKey?.startsWith(prefix)) continue;
      const marker = parseUiaHistoryObservation(localStorage.getItem(storageKey));
      if (marker && storageKey === `${prefix}${marker.actionId}`)
        byAction.set(marker.actionId, marker);
    }
    return [...byAction.values()];
  } catch {
    return [];
  }
}

/** 正式消息的回合身份。优先 `turnId`；content.rs 的正式投影也可能用不参与渲染的
 *  `turn` 证据块携带同一原生记录的 turnId（旧服务端两者都无）。取不到返回 null——
 *  前端绝不从正文、时间或序号猜测回合身份。 */
function formalMessageTurnId(message: { turnId?: string | null; blocks?: unknown }): string | null {
  if (typeof message.turnId === "string" && message.turnId) return message.turnId;
  if (!Array.isArray(message.blocks)) return null;
  for (const block of message.blocks) {
    if (!block || typeof block !== "object") continue;
    const candidate = block as { kind?: unknown; turnId?: unknown };
    if (candidate.kind === "turn" && typeof candidate.turnId === "string" && candidate.turnId)
      return candidate.turnId;
  }
  return null;
}

function codexDraftKey(
  identity: string,
  scope: string | null,
  form: string,
  partial?: string | null
): string {
  return JSON.stringify([identity, scope, form, ...(partial == null ? [] : [partial])]);
}

/** 移稿只用于已经确认归属的键。显式空稿也有版本，不能按正文是否非空筛掉。 */
function moveCodexDrafts(
  previous: SessionComposerDraftMap,
  mappings: string[][]
): SessionComposerDraftMap {
  let next = previous;
  for (const [source, target] of mappings) {
    const staged = previous[source];
    let backupKey = `${source}:alternate`;
    if (!staged && !previous[backupKey]?.text) continue;
    if (next === previous) next = { ...previous };
    const current = previous[target];
    if (staged) {
      next[target] = {
        ...staged,
        revision: Math.max(staged.revision, (current?.revision ?? -1) + 1),
      };
      delete next[source];
    }
    let destination = `${target}:alternate`;
    while (next[destination]?.text) destination += ":next";
    if (staged && current?.text) {
      next[destination] = current;
      destination += ":next";
    }
    while (previous[backupKey]?.text) {
      next[destination] = previous[backupKey];
      delete next[backupKey];
      backupKey += ":next";
      destination += ":next";
    }
  }
  return next;
}

/** 暂存身份随带字段存在草稿键里。未知/冲突的完整资格不会消费它。 */
function recoverMatchingCodexDrafts(
  previous: SessionComposerDraftMap,
  identity: string,
  scope: string,
  info: SendInfo
): SessionComposerDraftMap {
  const partials = new Set<string>();
  for (const key of Object.keys(previous)) {
    try {
      const tuple: unknown = JSON.parse(key.replace(/:alternate(?::next)*$/, ""));
      if (
        !Array.isArray(tuple) ||
        tuple.length !== 4 ||
        tuple[0] !== identity ||
        tuple[1] !== null ||
        typeof tuple[3] !== "string"
      )
        continue;
      const fields: unknown = JSON.parse(tuple[3]);
      if (!Array.isArray(fields) || fields.length !== 2) continue;
      const [pair, host] = fields;
      if (
        (pair !== null || host !== null) &&
        (pair === null || pair === info.pairingScope) &&
        (host === null || host === info.hostId)
      )
        partials.add(tuple[3]);
    } catch {
      // 其他工具或旧版键不是可证明归属的部分范围稿。
    }
  }
  // 字段分别相容不等于多份暂存同源。有歧义时不把任何候选带入正文或备稿。
  if (partials.size !== 1) return previous;
  const [partial] = partials;
  return moveCodexDrafts(
    previous,
    ["app", "cli"].map((form) => [
      codexDraftKey(identity, null, form, partial),
      codexDraftKey(identity, scope, form),
    ])
  );
}

export default function SessionDetail(props: SessionDetailProps) {
  // 阅读偏好跨会话保留，离开详情页后按原有生命周期重置。
  const [fontScale, setFontScale] = useState(1);
  const [fileRatioV, setFileRatioV] = useState(0.5);
  const [fileRatioH, setFileRatioH] = useState(0.5);
  const { agentType, id, form } = props.session;
  const appForm = agentType === "codex" && form === "app";
  // 同线程切换 App/CLI 时保留发送组件；跨会话才重挂。
  const sessionKey = JSON.stringify([agentType, props.session.dshInstanceId, id]);
  // 同线程两种形态可显示继承稿，但只有显式编辑或提交才建立目标自己的版本。
  const draftIdentity = sessionKey;
  const [codexDraftScopes, setCodexDraftScopes] = useState<ReadonlyMap<string, string>>(
    () => new Map()
  );
  const knownDraftScope = codexDraftScopes.get(draftIdentity);
  const [draftScopeHold, setDraftScopeHold] = useState<{
    identity: string;
    partial: string;
  } | null>(null);
  const draftHoldKey = draftScopeHold?.identity === draftIdentity ? draftScopeHold.partial : null;
  const draftUiaScopeKey = draftHoldKey === null ? (knownDraftScope ?? null) : null;
  const draftForm = appForm ? "app" : "cli";
  const otherForm = appForm ? "cli" : "app";
  const provisionalDraftKey = codexDraftKey(draftIdentity, null, draftForm);
  const otherProvisionalKey = codexDraftKey(draftIdentity, null, otherForm);
  const composerDraftKey =
    agentType === "codex"
      ? codexDraftKey(draftIdentity, draftUiaScopeKey, draftForm, draftHoldKey)
      : sessionKey;
  const otherDraftKey = codexDraftKey(draftIdentity, draftUiaScopeKey, otherForm, draftHoldKey);
  const alternateDraftKey =
    draftUiaScopeKey || draftHoldKey !== null ? `${composerDraftKey}:alternate` : null;
  const [localComposerDrafts, setLocalComposerDrafts] = useState<SessionComposerDraftMap>({});
  const [localEditDrafts, setLocalEditDrafts] = useState<SessionEditDraftMap>({});
  const localConsumedEditIdsRef = useRef<Record<string, Set<string>>>({});
  const composerDrafts = props.composerDrafts ?? localComposerDrafts;
  const setComposerDrafts = props.onComposerDraftsChange ?? setLocalComposerDrafts;
  const firstDraftScopeRef = useRef(new Map<string, string>());
  const onCodexDraftScope = useCallback(
    (info: SendInfo) => {
      const key = uiaRecoveryKey({ id, agentType, form: "app" }, info);
      if (!key) {
        const hasPartial = !!info.pairingScope || !!info.hostId;
        const partial = JSON.stringify([info.pairingScope || null, info.hostId || null]);
        // 先比较当前暂存。即使新字段与上次完整范围相容，也不能继续写入另一份暂存。
        // 只拿到互补字段同样不能证明同源，保存在各自键下。
        const exactHoldExists =
          hasPartial &&
          ["app", "cli"].some((form) => {
            const stagedKey = codexDraftKey(draftIdentity, null, form, partial);
            // 显式空稿也是可取回的版本。已有备稿时也沿用原暂存，不猜完整范围。
            return (
              composerDrafts[stagedKey] !== undefined ||
              composerDrafts[`${stagedKey}:alternate`] !== undefined
            );
          });
        const needsHold =
          exactHoldExists ||
          (draftHoldKey !== null
            ? draftHoldKey !== partial
            : !knownDraftScope || uiaScopeConflicts(knownDraftScope, info));
        if (hasPartial && needsHold) {
          if (!firstDraftScopeRef.current.has(draftIdentity))
            firstDraftScopeRef.current.set(draftIdentity, partial);
          setDraftScopeHold((previous) =>
            previous?.identity === draftIdentity && previous.partial === partial
              ? previous
              : { identity: draftIdentity, partial }
          );
        }
        return;
      }
      // 不只核对眼前的 hold。中间切入冲突范围后，先前的暂存仍可在匹配身份返回时取回。
      setComposerDrafts((previous) =>
        recoverMatchingCodexDrafts(previous, draftIdentity, key, info)
      );
      setDraftScopeHold(null);
      if (!firstDraftScopeRef.current.has(draftIdentity))
        firstDraftScopeRef.current.set(draftIdentity, key);
      setCodexDraftScopes((previous) =>
        previous.get(draftIdentity) === key ? previous : new Map(previous).set(draftIdentity, key)
      );
    },
    [
      id,
      agentType,
      draftIdentity,
      knownDraftScope,
      draftHoldKey,
      composerDrafts,
      setCodexDraftScopes,
      setDraftScopeHold,
      setComposerDrafts,
    ]
  );
  const hasProvisionalDraft =
    !!composerDrafts[provisionalDraftKey] || !!composerDrafts[otherProvisionalKey];
  const draftBinding = draftHoldKey ?? draftUiaScopeKey;
  useLayoutEffect(() => {
    if (
      !hasProvisionalDraft ||
      !draftBinding ||
      firstDraftScopeRef.current.get(draftIdentity) !== draftBinding
    )
      return;
    const mappings = [
      [provisionalDraftKey, composerDraftKey],
      [otherProvisionalKey, otherDraftKey],
    ];
    setComposerDrafts((previous) => moveCodexDrafts(previous, mappings));
  }, [
    hasProvisionalDraft,
    draftBinding,
    draftIdentity,
    provisionalDraftKey,
    composerDraftKey,
    otherProvisionalKey,
    otherDraftKey,
    setComposerDrafts,
  ]);
  const ownDraft = composerDrafts[composerDraftKey];
  const inheritedDraft =
    agentType === "codex" && !ownDraft ? composerDrafts[otherDraftKey] : undefined;
  const visibleDraft = ownDraft ?? inheritedDraft;
  const editDrafts = props.editDrafts ?? localEditDrafts;
  const setEditDrafts = props.onEditDraftsChange ?? setLocalEditDrafts;
  // 队列取稿按配对代际、原线程和已知范围归属；形态切换仍属同一原卡，
  // 不能在 App→CLI 时丢失待确认稿。重配或范围变化才隔离。
  const editDraftKey = JSON.stringify([
    props.draftHostEpoch ?? null,
    draftIdentity,
    draftUiaScopeKey ?? draftHoldKey,
  ]);
  // 仅无 App 配对代际且无已知范围的既有嵌入场景兼容旧父层候选。
  const legacyEditDraftKey =
    props.draftHostEpoch === undefined && !draftUiaScopeKey && !draftHoldKey ? sessionKey : null;
  const isConsumedForKey = useCallback(
    (actionId: string) => {
      if (props.isEditDraftConsumed)
        return (
          props.isEditDraftConsumed(editDraftKey, actionId) ||
          (legacyEditDraftKey !== null && props.isEditDraftConsumed(legacyEditDraftKey, actionId))
        );
      return localConsumedEditIdsRef.current[editDraftKey]?.has(actionId) === true;
    },
    [props.isEditDraftConsumed, editDraftKey, legacyEditDraftKey]
  );
  const enqueueEditDraft = useCallback(
    (draft: ComposerDraftRequest) => {
      // 此回调由取稿方在发请求时捕获。目标槽与配对代际不能在回包时重新选。
      if (draft.sessionKey !== undefined && draft.sessionKey !== sessionKey) return;
      const targetKey = editDraftKey;
      const alreadyConsumed = props.isEditDraftConsumed
        ? props.isEditDraftConsumed(targetKey, draft.actionId)
        : localConsumedEditIdsRef.current[targetKey]?.has(draft.actionId) === true;
      if (alreadyConsumed) return;
      setEditDrafts((current) => {
        const existing = current[targetKey] ?? [];
        if (existing.some((item) => item.actionId === draft.actionId)) return current;
        return {
          ...current,
          [targetKey]: [...existing, { ...draft, sessionKey, ownerDraftKey: targetKey }],
        };
      });
    },
    [props.isEditDraftConsumed, sessionKey, editDraftKey, setEditDrafts]
  );
  const consumeEditDraft = useCallback(
    (actionId: string) => {
      if (props.onEditDraftConsumed) {
        props.onEditDraftConsumed(editDraftKey, actionId);
        if (legacyEditDraftKey) props.onEditDraftConsumed(legacyEditDraftKey, actionId);
      } else {
        const existing = localConsumedEditIdsRef.current[editDraftKey] ?? new Set<string>();
        existing.add(actionId);
        localConsumedEditIdsRef.current[editDraftKey] = existing;
      }
      setEditDrafts((current) => ({
        ...current,
        [editDraftKey]: (current[editDraftKey] ?? []).filter(
          (draft) => draft.actionId !== actionId
        ),
        ...(legacyEditDraftKey
          ? {
              [legacyEditDraftKey]: (current[legacyEditDraftKey] ?? []).filter(
                (draft) => draft.actionId !== actionId
              ),
            }
          : {}),
      }));
    },
    [props.onEditDraftConsumed, editDraftKey, legacyEditDraftKey, setEditDrafts]
  );
  const [localQueueOnlyDrafts, setLocalQueueOnlyDrafts] = useState<SessionQueueOnlyMap>({});
  const queueOnlyDrafts = props.queueOnlyDrafts ?? localQueueOnlyDrafts;
  const setQueueOnlyDrafts = props.onQueueOnlyDraftsChange ?? setLocalQueueOnlyDrafts;
  const setQueueOnlyForSession = useCallback(
    (value: boolean) => {
      setQueueOnlyDrafts((current) => {
        if ((current[sessionKey] === true) === value) return current;
        const next = { ...current };
        if (value) next[sessionKey] = true;
        else delete next[sessionKey];
        return next;
      });
    },
    [sessionKey, setQueueOnlyDrafts]
  );
  const swapAlternateDraft = useCallback(() => {
    if (!alternateDraftKey) return;
    setComposerDrafts((previous) => {
      const alternate = previous[alternateDraftKey];
      if (!alternate?.text) return previous;
      const current = previous[composerDraftKey];
      const next = {
        ...previous,
        [composerDraftKey]: {
          text: alternate.text,
          revision: Math.max(current?.revision ?? 0, alternate.revision) + 1,
        },
      };
      let slot = alternateDraftKey;
      while (next[`${slot}:next`]?.text) {
        next[slot] = next[`${slot}:next`];
        slot += ":next";
      }
      if (current?.text) next[slot] = current;
      else delete next[slot];
      return next;
    });
  }, [alternateDraftKey, composerDraftKey, setComposerDrafts]);
  const changeDraftText = useCallback(
    (value: import("react").SetStateAction<string>, expectedRevision?: number) => {
      setComposerDrafts((current) => {
        const local = current[composerDraftKey];
        const { text = "", revision = 0 } = local ?? inheritedDraft ?? {};
        // 旧 Composer 的回执仍可清理原稿，但不能覆盖新实例已编辑的稿件。
        if (expectedRevision !== undefined && local?.revision !== expectedRevision) return current;
        return {
          ...current,
          [composerDraftKey]: {
            text: typeof value === "function" ? value(text) : value,
            revision: revision + 1,
          },
        };
      });
    },
    [composerDraftKey, inheritedDraft, setComposerDrafts]
  );
  const freezeDraftForSend = useCallback(
    (text: string): number => {
      if (!inheritedDraft) return ownDraft?.revision ?? 0;
      const revision = inheritedDraft.revision + 1;
      setComposerDrafts((current) =>
        current[composerDraftKey]
          ? current
          : {
              ...current,
              [composerDraftKey]: { text, revision },
            }
      );
      return revision;
    },
    [composerDraftKey, inheritedDraft, ownDraft?.revision, setComposerDrafts]
  );
  return (
    <SessionDetailContent
      key={sessionKey}
      {...props}
      appForm={appForm}
      fontScale={fontScale}
      setFontScale={setFontScale}
      fileRatioV={fileRatioV}
      setFileRatioV={setFileRatioV}
      fileRatioH={fileRatioH}
      setFileRatioH={setFileRatioH}
      onCodexDraftScope={onCodexDraftScope}
      draftUiaScopeKey={draftUiaScopeKey}
      swapAlternateDraft={
        alternateDraftKey && composerDrafts[alternateDraftKey]?.text
          ? swapAlternateDraft
          : undefined
      }
      draftText={visibleDraft?.text ?? ""}
      draftTextRevision={visibleDraft?.revision ?? 0}
      freezeDraftForSend={freezeDraftForSend}
      editDraftKey={editDraftKey}
      editDraft={
        editDrafts[editDraftKey]?.[0] ??
        (legacyEditDraftKey ? editDrafts[legacyEditDraftKey]?.[0] : undefined)
      }
      changeDraftText={changeDraftText}
      enqueueEditDraft={enqueueEditDraft}
      consumeEditDraft={consumeEditDraft}
      isEditDraftConsumed={isConsumedForKey}
      queueOnlyBySession={queueOnlyDrafts[sessionKey]}
      onQueueOnlyChange={setQueueOnlyForSession}
    />
  );
}

interface SessionDetailContentProps extends SessionDetailProps {
  appForm: boolean;
  fontScale: number;
  setFontScale: (scale: number) => void;
  fileRatioV: number;
  setFileRatioV: (ratio: number) => void;
  fileRatioH: number;
  setFileRatioH: (ratio: number) => void;
  onCodexDraftScope: (info: SendInfo) => void;
  draftUiaScopeKey: string | null;
  swapAlternateDraft?: () => void;
  draftText: string;
  draftTextRevision: number;
  freezeDraftForSend: (text: string) => number;
  editDraftKey: string;
  editDraft: ComposerDraftRequest | undefined;
  changeDraftText: (
    value: import("react").SetStateAction<string>,
    expectedRevision?: number
  ) => void;
  enqueueEditDraft: (draft: ComposerDraftRequest) => void;
  consumeEditDraft: (actionId: string) => void;
  isEditDraftConsumed: (actionId: string) => boolean;
  queueOnlyBySession: boolean;
  onQueueOnlyChange: (value: boolean) => void;
}

function SessionDetailContent({
  session,
  onBack,
  appForm,
  fontScale,
  setFontScale,
  fileRatioV,
  setFileRatioV,
  fileRatioH,
  setFileRatioH,
  onCodexDraftScope,
  draftUiaScopeKey,
  swapAlternateDraft,
  draftText,
  draftTextRevision,
  freezeDraftForSend,
  draftHostEpoch,
  editDraft,
  editDraftKey,
  changeDraftText,
  enqueueEditDraft,
  consumeEditDraft,
  isEditDraftConsumed,
  queueOnlyBySession,
  onQueueOnlyChange,
}: SessionDetailContentProps) {
  const contentIdentity = JSON.stringify([
    session.agentType,
    session.dshInstanceId ?? null,
    session.id,
    appForm,
  ]);
  const [messagesState, setMessagesState] = useState<{
    identity: string;
    messages: SessionMessage[];
    codexSavedSource?: "rollout" | "thread_history";
    uiaActionSet?: string;
    truncated: boolean;
  } | null>(null);
  const messages = messagesState?.identity === contentIdentity ? messagesState.messages : null;
  const codexSavedSource =
    messagesState?.identity === contentIdentity ? messagesState.codexSavedSource : undefined;
  const truncated = messagesState?.identity === contentIdentity ? messagesState.truncated : false;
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
  const codex = useCodexThread(session.id, appForm);
  const codexState = appForm && codex.stateSessionId === session.id ? codex.state : null;
  /** 附件图片资源控制器（Task 6）：整页共用一份，保证同会话消费者共享请求与
   *  object URL、全局最多两个在途；换会话时 hook 内部销毁旧 store。 */
  const artifactImages = useArtifactImages(session.id);
  // T05：页面共享停止控制器——**单例在本层持有**，composer 主按钮/紧凑入口与
  // 队列面板打断确认共用（stopping 互斥闸防多按钮各发一次破坏性打断；结果分诊、
  // 30 秒预算、Unknown 纪律都在 hook 内）。非 App 形态投影恒 null → 惰性控制器。
  const codexTurnControl = useCodexTurnControl(codexState, session.id, codex.refresh);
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
  const [codexSendInfo, setCodexSendInfo] = useState<{
    identity: string;
    info: SendInfo | null;
  } | null>(null);
  const onCodexSendInfo = useCallback(
    (info: SendInfo | null) => {
      setCodexSendInfo({ identity: contentIdentity, info });
      if (info) onCodexDraftScope(info);
    },
    [contentIdentity, onCodexDraftScope]
  );
  const axSendInfo =
    appForm &&
    codexSendInfo?.identity === contentIdentity &&
    codexSendInfo.info?.route === "desktop_ax"
      ? codexSendInfo.info
      : null;
  const currentCodexSendInfo =
    codexSendInfo?.identity === contentIdentity ? codexSendInfo.info : null;
  const uiaSendInfo =
    appForm && currentCodexSendInfo?.route === "desktop_uia" ? currentCodexSendInfo : null;
  /** Windows 原生队列：只读申报资格（票据/纯文本/宿主代际），不是 IPC 连接态。 */
  const nqSendInfo =
    appForm && currentCodexSendInfo?.route === "desktop_native_queue" ? currentCodexSendInfo : null;
  /** M2：服务端结论为当前线程可发送（原生 / IPC 文本兼容）时，旧 Desktop IPC 的
   *  断链观察不得在卡面冒充「不能远程操作原线程」——与 composer 的发送入口同口径，
   *  本变量只用于抑制旧通道灰灯，不参与任何选路。 */
  const m2TextQualified =
    currentCodexSendInfo?.codexWindowsText?.presentation === "native_ready" ||
    currentCodexSendInfo?.codexWindowsText?.presentation === "ipc_compat";
  const uiaHistoryKey =
    uiaRecoveryKey(session, currentCodexSendInfo) ??
    (appForm && !uiaScopeConflicts(draftUiaScopeKey ?? undefined, currentCodexSendInfo)
      ? draftUiaScopeKey
      : null);
  const [uiaHistoryStorageTick, setUiaHistoryStorageTick] = useState(0);
  const [uiaLocalObservations, setUiaLocalObservations] = useState<
    ReadonlyMap<string, readonly UiaHistoryObservation[]>
  >(() => new Map());
  useEffect(() => {
    if (!uiaHistoryKey) return;
    const onStorage = (event: StorageEvent) => {
      if (
        event.key === null ||
        event.key === `${uiaHistoryKey}:observed` ||
        event.key.startsWith(`${uiaHistoryKey}:observed:`)
      )
        setUiaHistoryStorageTick((tick) => tick + 1);
    };
    window.addEventListener("storage", onStorage);
    return () => window.removeEventListener("storage", onStorage);
  }, [uiaHistoryKey]);
  const [locallyCoveredUia, setLocallyCoveredUia] = useState<ReadonlySet<string>>(() => new Set());
  const liveUiaObservations = useMemo(() => {
    const byAction = new Map(
      readUiaHistoryObservations(uiaHistoryKey).map((item) => [item.actionId, item])
    );
    for (const item of uiaLocalObservations.get(uiaHistoryKey ?? "") ?? [])
      byAction.set(item.actionId, item);
    return [...byAction.values()];
  }, [uiaHistoryKey, uiaHistoryStorageTick, uiaLocalObservations]);
  // 本页一旦看见某个原动作的正式回读保护，就必须由本页自己的投影证明覆盖。
  // 其他标签验证后删除共享标记，不能删除本页尚未验证的证据。
  const [uiaRememberedObservations, setUiaRememberedObservations] = useState<
    ReadonlyMap<string, readonly UiaHistoryObservation[]>
  >(() => new Map());
  useEffect(() => {
    if (!uiaHistoryKey || liveUiaObservations.length === 0) return;
    setUiaRememberedObservations((previous) => {
      const existing = previous.get(uiaHistoryKey) ?? [];
      const byAction = new Map(existing.map((item) => [item.actionId, item]));
      let changed = false;
      for (const item of liveUiaObservations) {
        if (locallyCoveredUia.has(JSON.stringify([uiaHistoryKey, item.actionId]))) continue;
        if (byAction.has(item.actionId)) continue;
        byAction.set(item.actionId, item);
        changed = true;
      }
      if (!changed) return previous;
      return new Map(previous).set(uiaHistoryKey, [...byAction.values()]);
    });
  }, [uiaHistoryKey, liveUiaObservations, locallyCoveredUia]);
  const uiaObservations = useMemo(() => {
    const byAction = new Map<string, UiaHistoryObservation>();
    for (const item of uiaRememberedObservations.get(uiaHistoryKey ?? "") ?? [])
      byAction.set(item.actionId, item);
    for (const item of liveUiaObservations) byAction.set(item.actionId, item);
    return [...byAction.values()].filter(
      (item) => !locallyCoveredUia.has(JSON.stringify([uiaHistoryKey, item.actionId]))
    );
  }, [uiaHistoryKey, liveUiaObservations, uiaRememberedObservations, locallyCoveredUia]);
  const uiaActionSet = JSON.stringify(uiaObservations.map((item) => item.actionId).sort());
  // 原动作对应的正式用户消息和之后的回复须在 IPC 正文中实际连续出现。
  // 单独的 revision/连接变化既不说明正文已追上，也不说明 IPC 可以替换正式回读。
  const officialTurns = (messages ?? []).flatMap((m) => {
    // 沿用正式历史气泡的语义，不能把思考/工具条目算进问答正文。
    const role =
      m.kind === "user" || m.kind === "assistant"
        ? m.kind
        : m.kind === "message" && (m.role === "user" || m.role === "assistant")
          ? m.role
          : null;
    return role ? [{ role, content: m.content, ts: m.ts, turnId: formalMessageTurnId(m) }] : [];
  });
  const ipcTurns =
    codexState?.messages.filter(
      (m) =>
        (m.role === "user" && (m.kind === "message" || m.kind === "userMessage")) ||
        (m.role === "assistant" && (m.kind === "message" || m.kind === "agentMessage"))
    ) ?? [];
  const ipcCoversAllUiaActions =
    new Set(uiaObservations.map((item) => item.textDigest)).size === uiaObservations.length &&
    uiaObservations.every((uiaObservation) => {
      const observedIndices = uiaObservation.textDigest
        ? officialTurns.flatMap((m, index) =>
            m.role === "user" && digestUiaText(m.content) === uiaObservation.textDigest
              ? [index]
              : []
          )
        : [];
      // 没有原文摘要或存在同文歧义时，不能证明 IPC 覆盖原动作，继续保持正式历史。
      const observedIndex = observedIndices.length === 1 ? observedIndices[0] : -1;
      const nextUser = officialTurns.findIndex(
        (m, index) => index > observedIndex && m.role === "user"
      );
      const formalTail =
        observedIndex < 0
          ? []
          : officialTurns.slice(observedIndex, nextUser < 0 ? undefined : nextUser);
      const formalTurnIds = new Set(formalTail.flatMap((m) => (m.turnId ? [m.turnId] : [])));
      return (
        formalTail.length > 1 &&
        formalTail[0].content !== "" &&
        formalTail.some((m) => m.role === "assistant" && m.content !== "") &&
        formalTurnIds.size <= 1 &&
        ipcTurns.filter((message, index) => {
          if (message.role !== "user") return false;
          const slice = ipcTurns.slice(index, index + formalTail.length);
          const projectedTurnIds = new Set(slice.flatMap((m) => (m.turnId ? [m.turnId] : [])));
          const formalTurnId = formalTurnIds.size === 1 ? [...formalTurnIds][0] : null;
          const projectedTurnId = projectedTurnIds.size === 1 ? [...projectedTurnIds][0] : null;
          // 严格绑定：必须由双方共同取得可信回合身份。
          // ① 两侧各有唯一非空 turnId 且相等；或
          // ② 两侧逐位置都有相等且非空的时间戳（turnId 冲突时不得用时间戳兜底）。
          // 任一侧缺 turnId 且没有逐位置相等时间戳 → 不换源；只有正文相同永远不够，
          // 旧同文 IPC 帧不得移除已核对的正式历史保护。
          const sharedTurnId =
            formalTurnIds.size === 1 &&
            projectedTurnIds.size === 1 &&
            formalTurnId !== null &&
            formalTurnId === projectedTurnId;
          const conflictingTurnIds =
            formalTurnIds.size > 0 && projectedTurnIds.size > 0 && !sharedTurnId;
          const timestampBound =
            !conflictingTurnIds &&
            formalTail.length > 0 &&
            formalTail.every((formal, offset) => {
              const projected = slice[offset];
              return formal.ts != null && projected?.ts != null && formal.ts === projected.ts;
            });
          return (
            slice.length === formalTail.length &&
            projectedTurnIds.size <= 1 &&
            (sharedTurnId || timestampBound) &&
            formalTail.every((formal, offset) => {
              const projected = slice[offset];
              return (
                projected.role === formal.role &&
                projected.text === formal.content &&
                (formal.ts == null || projected.ts == null || formal.ts === projected.ts)
              );
            })
          );
        }).length === 1
      );
    });
  const ipcTail = codexState?.messages[codexState.messages.length - 1];
  const ipcHistoryGeneration = codexState
    ? JSON.stringify([
        codexState.projectionVersion?.instanceId,
        codexState.projectionVersion?.ownerEpoch,
        codexState.projectionVersion?.ownerGeneration,
        codexState.revision,
        ipcTail?.id,
        ipcTail?.ts,
      ])
    : null;
  const ipcHistoryGenerationRef = useRef(ipcHistoryGeneration);
  useLayoutEffect(() => {
    ipcHistoryGenerationRef.current = ipcHistoryGeneration;
  }, [ipcHistoryGeneration]);
  const useUiaHistory = uiaSendInfo !== null || uiaObservations.length > 0;
  useEffect(() => {
    if (
      !uiaHistoryKey ||
      uiaObservations.length === 0 ||
      !currentCodexSendInfo?.injectable ||
      currentCodexSendInfo.route !== "desktop_ipc" ||
      !codexState ||
      codexState.stale ||
      codexState.contentState !== "ready" ||
      !["controllable", "send_only", "read_only"].includes(codexState.availability) ||
      !ipcCoversAllUiaActions ||
      uiaObservations.some((item) => ipcHistoryGeneration === item.ipcGeneration) ||
      messagesState?.identity !== contentIdentity ||
      messagesState.uiaActionSet !== uiaActionSet
    )
      return;
    const observedIds = new Set(uiaObservations.map((item) => item.actionId));
    // 另一页可能在本帧提交后追加新动作。先纳入名单，再用同一次正式读回验证全部。
    if (
      readUiaHistoryObservations(uiaHistoryKey).some(
        (item) =>
          !observedIds.has(item.actionId) &&
          !locallyCoveredUia.has(JSON.stringify([uiaHistoryKey, item.actionId]))
      )
    ) {
      setUiaHistoryStorageTick((tick) => tick + 1);
      return;
    }
    try {
      for (const id of observedIds) localStorage.removeItem(`${uiaHistoryKey}:observed:${id}`);
      const legacy = parseUiaHistoryObservation(localStorage.getItem(`${uiaHistoryKey}:observed`));
      if (legacy && observedIds.has(legacy.actionId))
        localStorage.removeItem(`${uiaHistoryKey}:observed`);
    } catch {
      /* 仍可切回本页已验证的新鲜投影。 */
    }
    setLocallyCoveredUia(
      (previous) =>
        new Set([...previous, ...[...observedIds].map((id) => JSON.stringify([uiaHistoryKey, id]))])
    );
    setUiaRememberedObservations((previous) => {
      if (!previous.has(uiaHistoryKey)) return previous;
      const next = new Map(previous);
      const remaining = previous
        .get(uiaHistoryKey)
        ?.filter((item) => !observedIds.has(item.actionId));
      if (remaining?.length) next.set(uiaHistoryKey, remaining);
      else next.delete(uiaHistoryKey);
      return next;
    });
    setUiaLocalObservations((previous) => {
      if (!previous.has(uiaHistoryKey)) return previous;
      const next = new Map(previous);
      const remaining = previous
        .get(uiaHistoryKey)
        ?.filter((item) => !observedIds.has(item.actionId));
      if (remaining?.length) next.set(uiaHistoryKey, remaining);
      else next.delete(uiaHistoryKey);
      return next;
    });
    setUiaHistoryStorageTick((tick) => tick + 1);
  }, [
    uiaHistoryKey,
    uiaObservations,
    uiaActionSet,
    currentCodexSendInfo,
    codexState,
    ipcHistoryGeneration,
    ipcCoversAllUiaActions,
    locallyCoveredUia,
    messagesState,
    contentIdentity,
  ]);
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
  const nativeConversation =
    nativeRoute &&
    showNativeHistory !== true &&
    (showNativeHistory === false || currentNative?.complete === true);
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
  const bumpSendInfo = useCallback(() => setSendInfoTick((t) => t + 1), []);
  // R02：消息进入 codex 队列后也必须重拉 send-info——空暂停在发送前自隐，
  // 但新消息留队后暂停会冻结接力，必须立即显示“队列已暂停，恢复后发送”。
  const bumpQueue = useCallback(() => {
    setQueueTick((t) => t + 1);
    bumpSendInfo();
  }, [bumpSendInfo]);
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
  // R-T4：队列暂停事实（旧载荷缺省 undefined → 与 false 同签——只有真实翻转才触发）
  const codexQueuePaused = codexState?.queuePaused === true;
  const codexStale = codexState?.stale === true;
  const prevFrameSigRef = useRef<string | null>(null);
  const sendInfoDebounceRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const sendInfoFirstPendingAtRef = useRef<number | null>(null);
  useEffect(() => {
    // 帧签名：档位 / 运行态 / pending 数 / revision / 队列暂停 / stale 任一变化 = 一帧事件。
    // 首拍（null → 首帧）不触发——composer 挂载时本来就会拉一次。
    // Gate F 修正：挂载渲染（codexState=null）**不是帧**——不写哨兵。此前哨兵在
    // 挂载即被写成 null 态签名字符串，导致首帧（snapshot）被误判为变化：去抖
    // 250ms 后必然多拉一次 send-info（浪费请求；对照测试里会拉到过渡期响应）。
    // availability=null ⇔ codexState=null（投影未达），据此判定「非帧」。
    const sig =
      codexAvailability === null
        ? null
        : `${codexAvailability}|${codexRuntime}|${codexPendingCount}|${codexRevisionNow}|${codexQueuePaused ? "paused" : "resumed"}|${codexStale ? "stale" : "fresh"}`;
    if (sig === null) return;
    const prev = prevFrameSigRef.current;
    prevFrameSigRef.current = sig;
    // 首帧（prev=null = 哨兵未置）只记录不触发——composer 挂载时本来就拉一次；
    // 此后只有签名真变化（availability/runtimeStatus/pending 数/revision/queuePaused/stale）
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
    codexQueuePaused,
    codexStale,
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
  // R16：**稳定来源路由**——Codex App 会话只走投影+新控件，断链也不回旧 TUI 卡；
  // CLI 会话保持旧的终端卡路径。
  const [adaptResultUnknown, setAdaptResultUnknown] = useState(false);
  useEffect(() => {
    setAdaptResultUnknown(false);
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
  const onSkipChanged = useCallback(() => {
    void codex.refresh();
  }, [codex.refresh]);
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
  const codexProjectionActive =
    codexState !== null &&
    (codexState.availability === "controllable" ||
      codexState.availability === "send_only" ||
      codexState.availability === "read_only");
  // IPC 序号和落盘序号不可比较。过期时显式切换整页，不静默回退或混排。
  const [preferCodexDisk, setPreferCodexDisk] = useState(false);
  const [showCodexSqlite, setShowCodexSqlite] = useState(false);
  useEffect(() => {
    setShowCodexSqlite(false);
    setPreferCodexDisk(false);
  }, [appForm, session.id, session.agentType, session.dshInstanceId]);
  /* Windows 原生队列（`desktop_native_queue`）：正文唯一权威来源是
   * `/session-messages`（原卡正式历史）。NQ 路由在场时不挂 IPC 投影正文、
   * 不提供 SQLite `thread_history` 切换（服务端同样拒绝该来源）。 */
  const nqHistoryActive = nqSendInfo !== null;
  const formalOnlyHistory = useUiaHistory || nqHistoryActive;
  const effectiveShowCodexSqlite = appForm && showCodexSqlite && !formalOnlyHistory;
  const canChooseCodexDisk =
    !formalOnlyHistory && codexProjectionActive && codexState?.stale === true && !!messages?.length;
  const codexProjectionBody =
    !formalOnlyHistory &&
    codexProjectionActive &&
    !effectiveShowCodexSqlite &&
    !(canChooseCodexDisk && preferCodexDisk);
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
  /** Windows 原生队列：observed/replied 时立即重拉原卡正式历史（唯一正文来源）。 */
  const refreshSendHistory = useCallback(() => setRefreshTick((tick) => tick + 1), []);
  const onUiaDelivered = useCallback(
    (key: string, actionId: string, textDigest?: string) => {
      const observation = { actionId, textDigest, ipcGeneration: ipcHistoryGenerationRef.current };
      try {
        // 旧版单槽仅作兼容镜像；真正的多动作保护在按动作键和本页记忆中。
        localStorage.setItem(`${key}:observed`, JSON.stringify(observation));
        localStorage.setItem(`${key}:observed:${actionId}`, JSON.stringify(observation));
      } catch {
        /* 同页的正式回读不依赖存储成功。 */
      }
      setUiaLocalObservations((previous) => {
        const items = previous.get(key) ?? [];
        if (items.some((item) => item.actionId === actionId)) return previous;
        return new Map(previous).set(key, [...items, observation]);
      });
      setRefreshTick((tick) => tick + 1);
    },
    [setUiaLocalObservations]
  );
  useEffect(() => {
    if (!appForm) return;
    let alive = true;
    void (async () => {
      try {
        const details = await fetchCodexAdaptStatus(session.id);
        if (alive) {
          setAdaptHintVisible(!details.hintSeen);
          setAdaptResultUnknown(details.resultUnknown === true);
        }
      } catch {
        // 读不到详情不打扰用户（提示只是辅助）。
      }
    })();
    return () => {
      alive = false;
    };
  }, [appForm, session.id, refreshTick, queueTick]);
  // 折叠覆盖表：seq → 强制折叠/展开；缺省走默认折叠语义（见 isCollapsed）
  const [expandedOverride, setExpandedOverride] = useState<Map<number, boolean>>(new Map());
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
  // 该会话涉及的文件（/session-files 提取结果，M3+）：一份数据两用——
  // fileEntries 驱动文件面板列表，派生 Set 驱动正文路径链接化
  const [fileEntries, setFileEntries] = useState<SessionFileEntry[]>([]);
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
  // 追溯档位（M3+ 用户裁决 3）：面板三档 200/500/1000，切档重拉
  const [fileScope, setFileScope] = useState<number>(FILE_DEFAULT_SCOPE);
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
      codexState === null
        ? []
        : boundedCodexHistoryWindow(
            codexState.messages,
            codex.historyPages,
            codexState.historyToken ?? "",
            codex.retained
          ),
    [codexState, codex.historyPages, codex.retained]
  );
  /** 文件面板视图：后端条目 + 缺失结构化引用；来源优先级/已修改标志保持后端口径，
   *  排序按本次范围内的最近引用倒序（其余条目保持后端相对顺序）。 */
  const fileView = useMemo(
    () => buildArtifactFileView(fileEntries, fileReferenceRange),
    [fileEntries, fileReferenceRange]
  );
  /** 五页定位状态机（纯逻辑在 useArtifactJump；本组件只接线、切布局与高亮）。 */
  const artifactJump = useArtifactJump({
    sessionId: session.id,
    state: codexState,
    historyPages: codexState === null ? [] : codex.historyPages,
    retained: codexState === null ? [] : codex.retained,
    loadEarlier: codex.loadEarlier,
    fileEntries,
  });
  // 书签表（M3+）：初值从模块级 store 读——SessionDetail 卸载重挂后仍恢复
  const [bookmarks, setBookmarks] = useState<Bookmark[]>(() => listBookmarks(session.id));
  // 跳转失败提示（书签指向更早范围，当前窗口内找不到）
  const [bookmarkJumpMiss, setBookmarkJumpMiss] = useState(false);
  // 方向判定（2026-10-27 用户裁决 U1：宽 > 高 × 1.2 = 横屏，其余竖屏）：默认布局与
  // 分辨率变化时的重置都以它为唯一依据；变化监听见下方「方向变化」effect
  const viewportKind = useViewportKind();
  // 预览态初值按当前方向给默认（U2/U3）：横屏 = 右栏文件看板 + 左右分屏；竖屏 = null = 聊天框。
  // 用 lazy initializer 而非「先 null 再 effect 补齐」——后者会先画一帧纯聊天再弹出右栏
  // N06：该会话的只读模型摘要（DSH 专属；缺失 = 无证不显示）。
  const [dshModelSummary, setDshModelSummary] = useState<DshModelSummary | null>(null);
  const [preview, setPreview] = useState<PreviewState | null>(() =>
    defaultPreviewFor(viewportKind)
  );
  /** Task 7：定位动作在窄屏关闭的全屏预览快照——失败/结束后可原样返回；
   *  宽屏分屏下预览仍在，快照为 null（不需要返回入口）。 */
  const [jumpReturnPreview, setJumpReturnPreview] = useState<PreviewState | null>(null);
  /** Task 7：命中高亮的计时器与已标记 DOM 节点（清理时逐个摘属性）。 */
  const jumpHighlightTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const jumpHighlightNodesRef = useRef<HTMLElement[]>([]);
  // 分屏容器 ref：拖动换算的尺寸来源（SplitHandle 内取 getBoundingClientRect）
  const splitRef = useRef<HTMLDivElement>(null);
  // 消息区 ref（滚动到底 / 加载更早的位置锚定）
  const messageAreaRef = useRef<HTMLDivElement>(null);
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
  const approveMounted = !isZcodeSession && (session.status === "waiting" || planPending);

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
    if (session.agentType !== "opencode") return;
    let alive = true;
    let inflight = false;
    let pending = false;
    const load = () => {
      if (!alive) return;
      if (inflight) {
        pending = true;
        return;
      }
      inflight = true;
      setLoading(true);
      setError(null);
      const reqIdentity = contentIdentity;
      fetchSessionMessages(session.agentType, session.id, limit)
        .then((pg) => {
          if (!alive) return;
          setMessagesState({
            identity: reqIdentity,
            messages: pg.messages,
            codexSavedSource: pg.codexSavedSource,
            truncated: pg.truncated,
          });
        })
        .catch((e: unknown) => {
          if (alive) setError({ status: e instanceof ApiError ? e.status : null });
        })
        .finally(() => {
          if (!alive) return;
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
      nativeHistoryReload.current = null;
    };
  }, [session.agentType, session.id, limit]);

  // 消息流拉取：挂载 / limit 变化 / 手动刷新时重拉（整页替换；M3 不做增量追加
  // 与滚动位置保持——「加载更多」按钮替代无限滚动的裁决即含此简化）
  const messagesRequestRef = useRef(0);
  useEffect(() => {
    if (session.agentType === "opencode") {
      if (lastNativeHistoryTick.current !== refreshTick) nativeHistoryReload.current?.();
      lastNativeHistoryTick.current = refreshTick;
      return;
    }
    let alive = true;
    const reqId = ++messagesRequestRef.current;
    const reqIdentity = contentIdentity;
    setLoading(true);
    setError(null);
    fetchSessionMessages(
      session.agentType,
      session.id,
      limit,
      session.dshInstanceId,
      false,
      effectiveShowCodexSqlite ? "thread_history" : undefined
    )
      .then((pg) => {
        if (!alive || reqId !== messagesRequestRef.current) return;
        setMessagesState({
          identity: reqIdentity,
          messages: pg.messages,
          codexSavedSource: pg.codexSavedSource,
          uiaActionSet,
          truncated: pg.truncated,
        });
        setDshModelSummary(pg.dshModelSummary ?? null);
      })
      .catch((e: unknown) => {
        if (alive && reqId === messagesRequestRef.current) {
          setError({ status: e instanceof ApiError ? e.status : null });
        }
      })
      .finally(() => {
        if (alive && reqId === messagesRequestRef.current) setLoading(false);
      });
    return () => {
      alive = false;
    };
  }, [
    session.agentType,
    session.id,
    session.dshInstanceId,
    appForm,
    limit,
    refreshTick,
    effectiveShowCodexSqlite,
    uiaActionSet,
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
  // 迟到响应防串：请求序号 + 目标哨兵（实例/会话/档位）。只有最新一次请求且目标
  // 未变才落地；换实例、换会话、换档位后旧回包一律丢弃，不会把 B 的列表写进 A。
  const filePanelOpen = preview !== null && preview.sheet === "files";
  // 面板打开期间跟随正文刷新周期；关闭时钉在 0（依赖数组需可静态分析的标量）。
  const fileRefreshTick = filePanelOpen ? refreshTick : 0;
  const fileRequestSeq = useRef(0);
  const fileTargetRef = useRef<string>("");
  useEffect(() => {
    const target = JSON.stringify([
      session.agentType,
      session.dshInstanceId ?? null,
      session.id,
      fileScope,
    ]);
    fileTargetRef.current = target;
    const seq = ++fileRequestSeq.current;
    let alive = true;
    setFileLoading(true);
    fetchSessionFiles(session.agentType, session.id, fileScope, session.dshInstanceId)
      .then((pg) => {
        if (!alive) return;
        // 双重哨兵：卸载/目标变化 + 请求序号（并发时只认最后一次）。
        if (fileTargetRef.current !== target || seq !== fileRequestSeq.current) return;
        setFileEntries(pg.files);
        setFileMedia(pg.media ?? []);
        setFileTruncated(pg.truncated);
      })
      .finally(() => {
        if (alive && seq === fileRequestSeq.current) setFileLoading(false);
      });
    return () => {
      alive = false;
    };
  }, [
    session.agentType,
    session.id,
    session.dshInstanceId,
    fileScope,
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
    let alive = true;
    fetchSessionSubagents(session.agentType, session.id, session.dshInstanceId)
      .then((v) => {
        if (alive) setSubagentList(v);
      })
      .catch(() => {
        /* 静默：保留上一份；首拉失败维持 null */
      });
    return () => {
      alive = false;
    };
  }, [session.agentType, session.id, session.dshInstanceId, subagentTick]);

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

  // 总结模式下的「最后 assistant 总结」：倒数第一条 assistant
  const lastAssistantSeq = useMemo(() => {
    if (!messages) return null;
    for (let i = messages.length - 1; i >= 0; i -= 1) {
      if (messages[i].kind === "assistant") return messages[i].seq;
    }
    return null;
  }, [messages]);

  const isCollapsed = useCallback(
    (m: SessionMessage): boolean => {
      const forced = expandedOverride.get(m.seq);
      if (forced !== undefined) return forced; // 手动展开/再折叠优先
      // 过程一键折叠模式位（2026-10-04）：开着时过程消息一律收起——含折叠后
      // 新到达的条目（wire 默认 tool-result 展开，缺这层「过程折叠」永远够不到
      // 它们，按钮在运行态是 no-op，见 collapseAll 注释）
      if (processAllCollapsed && isProcessKind(m.kind)) return true;
      // T1：plan 一等卡片恒展开——运行态与总结态都不折叠（豁免总结模式折叠）
      // T7：plan-file 计划文件卡同为入口卡，恒展开（与 plan 同款豁免）
      if (m.kind === "plan" || m.kind === "plan-file") return false;
      if (isSummary) {
        // 总结模式：user 直显；assistant 只显最后总结；过程消息全折叠
        if (m.kind === "user") return false;
        if (m.kind === "assistant") return m.seq !== lastAssistantSeq;
        return true;
      }
      // 运行中：保持 wire collapsed 字段语义（thinking / tool-call 恒折叠）
      return m.collapsed;
    },
    [expandedOverride, processAllCollapsed, isSummary, lastAssistantSeq]
  );

  const toggleCollapsed = useCallback(
    (m: SessionMessage) => {
      setExpandedOverride((prev) => {
        const next = new Map(prev);
        next.set(m.seq, !isCollapsed(m));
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
  // <768px 全屏；手动切换随时覆盖该默认值。2026-10-27 起横屏恒 split-h（见 defaultPreviewMode）。
  // 正文进入 → files sheet 选中该文件，backToList=false（无返回列表按钮，既有行为不变）
  const openFile = useCallback(
    (path: string) => {
      setPreview((p) => ({
        sheet: "files",
        open: { kind: "file", path },
        mode: defaultPreviewMode(),
        backToList: false,
        // 每次显式打开都推进刷新键（同一路径再点一次也重读当前内容）
        openSeq: (p?.openSeq ?? 0) + 1,
      }));
    },
    [defaultPreviewMode]
  );

  // 暂存条目和在途上传由 composer 持有，预览不得切换当前对话布局。
  const previewStagedAttachment = useCallback((path: string, stagedAttachmentId?: string) => {
    setPreview((p) => ({
      sheet: "files",
      open: { kind: "file", path, stagedAttachmentId },
      mode: p?.mode ?? "fullscreen",
      backToList: false,
      openSeq: (p?.openSeq ?? 0) + 1,
    }));
  }, []);

  // 从文件看板进入单文件预览（M3+）：backToList=true → 预览页头显示返回按钮；
  // 布局沿用当前 mode（往返保持，用户裁决「布局保持」）
  const openFileFromList = useCallback((path: string) => {
    setPreview((p) => ({
      sheet: "files",
      open: { kind: "file", path },
      mode: p?.mode ?? "fullscreen",
      backToList: true,
      openSeq: (p?.openSeq ?? 0) + 1,
    }));
  }, []);

  const openDshMedia = (item: DshMediaReference, backToList = false) => {
    setPreview((previous) => ({
      sheet: "files",
      open: { kind: "file", path: item.name, mediaRefId: item.refId },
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
      setPreview((p) => ({
        sheet: "subagents",
        open: { kind: "subagent", id },
        mode: defaultPreviewMode(),
        backToList: true,
        openSeq: p?.openSeq ?? 0,
      }));
    },
    [defaultPreviewMode]
  );

  // 清单看板点卡进入（观察台 §二.5）：沿用当前 mode（往返保持，openFileFromList 同款）
  const openSubagentFromList = useCallback((id: string) => {
    setPreview((p) => ({
      sheet: "subagents",
      open: { kind: "subagent", id },
      mode: p?.mode ?? "fullscreen",
      backToList: true,
      openSeq: p?.openSeq ?? 0,
    }));
  }, []);

  // 顶栏 sheet 钮切换（T1 sheet 化）：两看板平级互切；跨 sheet 的选中态不携带
  // （file 选中在 subagents sheet 无从显示，反之亦然）→ 一并收回看板态
  const switchSheet = useCallback((sheet: "files" | "subagents") => {
    setPreview((p) =>
      p === null || p.sheet === sheet
        ? p
        : { ...p, sheet, open: { kind: "none" }, backToList: false }
    );
  }, []);

  // 页头面板入口（M3+）：默认布局见 defaultPreviewMode（横屏恒 split-h；竖屏沿用
  // ≥768px 口径）。2026-10-27 起横屏进详情时面板本就开着，此钮即「收起右栏」。
  // 面板开启态 = files sheet 看板态（页头按钮高亮依据；文件预览/子 agent 详情
  // 不算——那是从看板或正文进入的下一层）；再点收回（ZCode 式排版，2026-09-16 用户裁决）
  const panelOpen = preview !== null && preview.sheet === "files" && preview.open.kind === "none";
  const togglePanel = useCallback(() => {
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
  }, [defaultPreviewMode]);

  const closePreview = useCallback(() => setPreview(null), []);

  /** 文件池入口（Task 6：fileChange chip 超限汇总行）：已开着文件面板则保持，
   *  否则切到文件面板（沿用当前布局口径；文件选中态收回一级看板）。 */
  const showFilePanel = useCallback(() => {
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
  }, [defaultPreviewMode]);

  // 从二级内容（文件预览 / 子 agent 详情）返回所在 sheet 的看板态（保持当前布局 mode）
  const backToBoard = useCallback(() => {
    setPreview((p) => (p ? { ...p, open: { kind: "none" }, backToList: false } : p));
  }, []);

  // 布局切换（顶栏 sheet bar 唯一实例，S5 裁决——预览组件内部的切换器已删）
  const changePreviewMode = useCallback((mode: PreviewMode) => {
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
      if (current?.mode === "fullscreen") {
        setJumpReturnPreview(current);
        setPreview(null);
      } else {
        setJumpReturnPreview(null);
      }
      clearJumpHighlight();
      void artifactJump.jump(target);
    },
    [preview, artifactJump, clearJumpHighlight]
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
  const locateFileInMessages = useCallback(
    (path: string) => {
      const matched = fileView.find((entry) => entry.path === path);
      // 从附件卡直达预览时，打开的可能是附件的展示原文（与后端展示路径不同形态）：
      // 只用**同一 path** 的结构化附件身份键补足，不猜别名。
      const fromArtifact =
        fileReferenceRange
          .flatMap((message) => message.artifacts ?? [])
          .find((artifact) => artifact.path === path)?.fileKey ?? null;
      startArtifactJump({ fileKey: matched?.fileKey ?? fromArtifact, path });
    },
    [fileView, fileReferenceRange, startArtifactJump]
  );

  /** 返回定位前被关闭的全屏预览（失败/结束后仍能回到原文件预览）。 */
  const returnToJumpPreview = useCallback(() => {
    if (jumpReturnPreview === null) return;
    setPreview(jumpReturnPreview);
    setJumpReturnPreview(null);
  }, [jumpReturnPreview]);

  /** 关闭定位提示（结束本次动作；高亮与返回快照一并清理）。 */
  const dismissJumpBanner = useCallback(() => {
    clearJumpHighlight();
    setJumpReturnPreview(null);
    artifactJump.reset();
  }, [artifactJump, clearJumpHighlight]);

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
    const deadline = Date.now() + ARTIFACT_JUMP_DOM_WAIT_MS;
    const attempt = () => {
      if (cancelled) return;
      const area = messageAreaRef.current;
      let messageEl: HTMLElement | null = null;
      if (area !== null) {
        for (const el of area.querySelectorAll<HTMLElement>("[data-message-id]")) {
          if (el.getAttribute("data-message-id") === hit.messageId) {
            messageEl = el;
            break;
          }
        }
      }
      if (messageEl !== null) {
        const node = jumpHitNode(messageEl, hit);
        messageEl.setAttribute("data-jump-hit", "true");
        const marked = [messageEl];
        if (node !== null && node !== messageEl) {
          node.setAttribute("data-jump-node", "true");
          marked.push(node);
        }
        jumpHighlightNodesRef.current = marked;
        const scrollTarget = node ?? messageEl;
        if (typeof scrollTarget.scrollIntoView === "function") {
          scrollTarget.scrollIntoView({ block: "center" });
        }
        jumpHighlightTimerRef.current = setTimeout(() => {
          jumpHighlightTimerRef.current = null;
          clearJumpHighlight();
        }, ARTIFACT_JUMP_HIGHLIGHT_MS);
        return;
      }
      if (Date.now() >= deadline) return; // 目标未出现：不滚错位置（结果条仍如实显示）
      raf = requestAnimationFrame(attempt);
    };
    attempt();
    return () => {
      cancelled = true;
      if (raf !== null) cancelAnimationFrame(raf);
    };
  }, [artifactJump.state, clearJumpHighlight]);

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
  }, [viewportKind]);

  // 消息渲染器（观察台 T6 起迁至 ./message-render 共用）：renderBody 消费本页
  // 既有 openFile（正文路径点击 → 预览）与 files（链接化路径集）
  const { renderBody, renderMarkdown, renderLinkifiedText } = useMessageRenderers({
    openFile,
    files,
  });

  const retry = useCallback(() => {
    setError(null);
    // P2-B：手动刷新（页头刷新按钮 / 错误重试）无条件落底，保留既有行为
    pollFollowRef.current = true;
    setRefreshTick((t) => t + 1);
    if (session.agentType === "dsh") bumpSendInfo();
  }, [session.agentType, bumpSendInfo]);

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
      setBookmarks(listBookmarks(session.id));
    });
    return () => {
      alive = false;
    };
  }, [session.id]);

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
      addBookmark(session.id, {
        color,
        seq: m.seq,
        anchor,
        preview: bookmarkPreview(m.content),
      });
      setBookmarks(listBookmarks(session.id));
      setBookmarkJumpMiss(false);
    },
    [session.id, topVisibleMessage]
  );

  const handleRemoveBookmark = useCallback(
    (color: string) => {
      removeBookmark(session.id, color);
      setBookmarks(listBookmarks(session.id));
    },
    [session.id]
  );

  const handleClearBookmarks = useCallback(() => {
    clearBookmarks(session.id);
    setBookmarks([]);
  }, [session.id]);

  // 跳转：按指纹在当前窗口查回消息 → seq → scrollIntoView（block:start 落在视口顶部）。
  // 查不到（书签指向更早的未加载消息）→ **自动逐级「加载更早」**直到命中或到顶
  // （M5 P3-c：刷新后窗口只剩尾部 200 条，书签目标在更早分页——旧实现只提示手动
  // 加载，跳转等于失效）；到顶仍未命中 → miss 横幅
  const pendingJumpRef = useRef<{ anchor: string; nextLimit: number } | null>(null);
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
      const row = messageAreaRef.current?.querySelector<HTMLElement>(`[data-seq="${target.seq}"]`);
      if (!row) return false;
      row.scrollIntoView({ block: "start" });
      return true;
    },
    [messages]
  );

  const pendingSourceJump = useRef<string | null>(null);
  const handleJumpBookmark = useCallback(
    (anchor: string) => {
      setBookmarkJumpMiss(false);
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
      // 扩窗经由 pendingJumpRef + setLimit——不直接依赖 limit，避免 setLimit 渲染
      // （messages 未变）触发的中间态误判成「仍找不到」而连锁扩到顶
      if (limit < MAX_LIMIT) {
        pendingJumpRef.current = {
          anchor,
          nextLimit: Math.min(limit + PAGE_LIMIT, MAX_LIMIT),
        };
        setJumpLoading(true);
        setLimit(Math.min(limit + PAGE_LIMIT, MAX_LIMIT));
      } else {
        setBookmarkJumpMiss(true);
      }
    },
    // setLimit 是 useState 稳定 setter（恒等），列入 deps 只为如实申报引用，
    // 不改变本回调随 limit/scrollAnchorIntoView 变化的重建时机。
    [limit, scrollAnchorIntoView, setLimit, nativeRoute, nativeConversation, setShowNativeHistory]
  );

  useEffect(() => {
    const anchor = pendingSourceJump.current;
    if (anchor === null) return;
    pendingSourceJump.current = null;
    handleJumpBookmark(anchor);
  }, [nativeConversation, handleJumpBookmark]);

  // 自动加载跳转的续查：**仅随 messages 变化重查**（deps 不含 limit）——
  // setLimit 引起的中间渲染不会误触发；命中滚动收尾；未命中且还能扩继续扩；
  // 到顶仍未命中 → miss。声明在滚动对齐 effect 之后：跳转滚动覆盖「落底」对齐
  useEffect(() => {
    if (messages === null) return;
    const pj = pendingJumpRef.current;
    if (pj === null) return;
    if (scrollAnchorIntoView(pj.anchor)) {
      pendingJumpRef.current = null;
      setJumpLoading(false);
      return;
    }
    if (pj.nextLimit < MAX_LIMIT) {
      const next = Math.min(pj.nextLimit + PAGE_LIMIT, MAX_LIMIT);
      pendingJumpRef.current = { anchor: pj.anchor, nextLimit: next };
      setLimit(next);
      return;
    }
    pendingJumpRef.current = null;
    setJumpLoading(false);
    setBookmarkJumpMiss(true);
  }, [messages, scrollAnchorIntoView]);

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
  const { renderQuestions: renderDshQuestions, groupKey: dshQuestionKey } = useDshSessionQuestions(
    dshQuestionInstance,
    session.id,
    refreshTick,
    dshTranscriptWaiting ? (lastDshInput?.seq ?? null) : null
  );
  const dshQuestionCard =
    dshQuestionInstance &&
    renderDshQuestions(
      dshTranscriptWaiting && (
        <p className="px-3 text-xs text-[var(--mut)]">
          {i18n.t("mobile.dshQuestions.consoleFallback")}
        </p>
      ),
      !isSummary
    );
  // 进入详情默认滚到最底部（最新消息在下方，用户裁决 2026-09-16）；且
  // 「加载更早消息」重拉后**保持原阅读位置**——记录重拉前的滚动高度差，
  // 新内容（更早消息）插在顶部后把差值补回去，视线不跳。
  // P2-B：轮询刷新（F6）数据落地时，仅在刷新前采样为贴底（距底 <120px）才
  // 跟随落底——上翻阅读历史时不被每 10s 拽回底部；首次加载与手动刷新
  // （pollFollowRef 初值 true / retry 置 true）仍无条件落底。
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
  const isToggleable = (m: SessionMessage) =>
    isProcessKind(m.kind) || (isSummary && m.kind === "assistant" && m.seq !== lastAssistantSeq);

  // Bug 8（M3 验收）：总结模式折叠提示。折叠数 = 当前被折叠的可折叠条数——
  // 70 条过程消息被静默折叠会被误读为「内容被截」，顶部提示行 + 展开/收起全部
  // 消除歧义（折叠本身是正确行为，不改动折叠语义）。
  // useMemo 保持引用稳定（expandAll 依赖它，逐渲染新建会让 useCallback 每拍失效）
  const toggleableMessages = useMemo(
    () => (messages !== null ? messages.filter(isToggleable) : []),
    // eslint-disable-next-line react-hooks/exhaustive-deps -- isToggleable 是渲染期纯函数（依赖 isSummary/lastAssistantSeq，已在下行列出）
    [messages, isSummary, lastAssistantSeq]
  );
  const collapsedCount = toggleableMessages.filter((m) => isCollapsed(m)).length;

  const expandAll = useCallback(() => {
    // 模式位复位 + 覆盖表强制展开（false = 强制展开）：只复位模式位不够——
    // wire 默认 thinking/tool-call 是折叠的，复位后它们会缩回去
    setProcessAllCollapsed(false);
    setExpandedOverride((prev) => {
      const next = new Map(prev);
      // 覆盖表值语义 = 强制折叠与否（false = 强制展开，见 isCollapsed）
      for (const m of toggleableMessages) next.set(m.seq, false);
      return next;
    });
  }, [toggleableMessages]);

  const collapseAll = useCallback(() => {
    // 修复（2026-10-04）：旧实现只清空覆盖表 = 回落 wire 默认，而运行态默认
    // tool-result 展开 → 未手动折叠过任何条时点击是 no-op，且「全折叠」在运行态
    // 不可达。改为**置模式位**（isCollapsed 消费）：覆盖既有条目与后续新条目
    // （sticky）；同时清覆盖表，甩掉历史单条展开的残留。
    setProcessAllCollapsed(true);
    setExpandedOverride(new Map());
  }, []);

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
  const handleAreaScroll = useCallback(() => {
    const el = messageAreaRef.current;
    if (!el) return;
    setShowJump(el.scrollHeight - el.scrollTop - el.clientHeight > JUMP_SHOW_THRESHOLD_PX);
    setShowJumpTop(el.scrollTop > JUMP_SHOW_THRESHOLD_PX);
  }, []);

  const jumpToLatest = useCallback(() => {
    const el = messageAreaRef.current;
    if (!el) return;
    pollFollowRef.current = true;
    el.scrollTop = el.scrollHeight;
    setShowJump(false);
  }, []);

  const jumpToTop = useCallback(() => {
    const el = messageAreaRef.current;
    if (!el) return;
    el.scrollTop = 0;
    setShowJumpTop(false);
  }, []);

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
  const nativeProcessToggle =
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
      : undefined;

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
      processToggle={
        nativeConversation
          ? nativeProcessToggle
          : !codexProjectionBody && toggleableMessages.length > 0
            ? {
                allCollapsed: collapsedCount === toggleableMessages.length,
                onToggle: collapsedCount === toggleableMessages.length ? expandAll : collapseAll,
              }
            : undefined
      }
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
  // - QuestionCard：**非结束态**挂载（丁T1 放宽），可用性由卡内 available 自隐兜底；
  // - ModeBar：常驻信息，不依赖 waiting 态。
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
  const cardDock = dockMounted ? (
    <div
      data-testid="card-dock"
      className="flex max-h-[35dvh] shrink-0 flex-col gap-2 overflow-y-auto"
    >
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
            key={`approve-${session.id}`}
            session={session}
            onPlanFeedbackReady={() => setPlanFeedbackActive(true)}
          />
        ))}
      {planFeedbackActive && (
        <PlanFeedbackBar
          key={`plan-fb-${session.id}`}
          sessionId={session.id}
          onDismiss={() => setPlanFeedbackActive(false)}
        />
      )}
      {/* 2026-10-20 复审 P2：Codex 控件**不跟随**旧 `isSummary`（idle/finished 时
          QuestionCard 的总结态隐藏条件）；能力、pending、屏障与队列按投影真实状态
          展示。QuestionCard 仍保持原总结态门（终端卡行为不变）。 */}
      {appForm && adaptResultUnknown && (
        <p
          data-testid="codex-result-unknown-note"
          className="rounded-xl border border-amber-500/40 bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-300"
        >
          {i18n.t("mobile.codex.adapt.diag_result_unknown")}
        </p>
      )}
      {appForm && codexState === null && (
        <button
          type="button"
          className="self-start px-3 py-1 text-xs underline"
          onClick={() => setCodexAdaptOpen(true)}
        >
          {i18n.t("mobile.codex.adapt.title")}
        </button>
      )}
      {codexAdaptOpen && (
        <CodexAdaptSheet
          key={`codex-adapt-${session.id}`}
          sessionId={session.id}
          open={codexAdaptOpen}
          onClose={() => setCodexAdaptOpen(false)}
          // R07：能力表消费**页面同版**事实（含展示缓存补过的 support），
          // 不读独立 GET 的旧快照。
          // NQ 候选不展示 IPC 能力表/操作状态（适配详情只保留系统/版本与开关）。
          effectiveOperations={nqSendInfo === null ? codexDisplay.operations : undefined}
          axSendInfo={axSendInfo}
          uiaSendInfo={uiaSendInfo}
          nativeQueue={nqSendInfo !== null}
          // M2：Windows 文本路由的服务端投影（只读）。原生队列路线的 send-info
          // 不在 ax/uia 两份里，故显式传入当前这条会话的**同一份** send-info 快照
          // ——适配面板只展示服务端结论，不本地判定路由。
          windowsText={currentCodexSendInfo?.codexWindowsText}
        />
      )}
      {axSendInfo !== null && (
        <p data-testid="codex-ax-send-note" className="text-xs text-[var(--mut)]">
          {codexAxStatusCopy(axSendInfo)}
        </p>
      )}
      {uiaSendInfo !== null && (
        <p
          data-testid="codex-uia-send-note"
          data-reason={uiaSendInfo.reasonCode}
          className="text-xs text-[var(--mut)]"
        >
          {desktopUiaStatusCopy(uiaSendInfo)}
        </p>
      )}
      {/* M2：Windows Codex App 纯文本路由的服务端结论（只读）。
          - 「偏好开启 / 环境未启用 / 线程无资格 / 可发送 / 兼容路由」五态分开呈现，
            **不合成一个「原生开关绿灯」**；
          - 只消费服务端下发的 `presentation` / `reasonCode` / `environment`，
            **前端不决定路由**；
          - 未知原因码保守落到「线程无资格」，不上屏 backend debug 字符串。 */}
      {currentCodexSendInfo?.codexWindowsText && (
        <div data-testid="codex-windows-text-state" className="text-xs text-[var(--mut)]">
          {windowsCodexTextPreferenceCopy(currentCodexSendInfo.codexWindowsText) && (
            <p data-testid="codex-windows-text-preference-on">
              {windowsCodexTextPreferenceCopy(currentCodexSendInfo.codexWindowsText)}
            </p>
          )}
          {windowsCodexTextEnvironmentCopy(currentCodexSendInfo.codexWindowsText) && (
            <p data-testid="codex-windows-text-environment-inactive">
              {windowsCodexTextEnvironmentCopy(currentCodexSendInfo.codexWindowsText)}
            </p>
          )}
          {windowsCodexTextPresentationCopy(currentCodexSendInfo.codexWindowsText) && (
            <p data-testid="codex-windows-text-presentation">
              {windowsCodexTextPresentationCopy(currentCodexSendInfo.codexWindowsText)}
            </p>
          )}
          {currentCodexSendInfo.codexWindowsText.reasonCode && (
            <p data-testid="codex-windows-text-reason">
              {windowsCodexTextReasonCopy(currentCodexSendInfo.codexWindowsText.reasonCode)}
            </p>
          )}
          {/* 诊断细码：主码给保守结论，细码说明到底缺什么（表外细码不渲染，
              不上屏机器码）。 */}
          {windowsCodexTextDiagnosticCopy(currentCodexSendInfo.codexWindowsText.diagnosticCode) && (
            <p data-testid="codex-windows-text-diagnostic">
              {windowsCodexTextDiagnosticCopy(currentCodexSendInfo.codexWindowsText.diagnosticCode)}
            </p>
          )}
        </div>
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
            // 已选 AX 时，IPC 断链只在详情解释，不否定独立发送通道。
            axSendInfo === null &&
            uiaSendInfo === null &&
            nqSendInfo === null &&
            // M2：服务端已判定当前线程可发送（原生 / IPC 兼容）时，旧 IPC 断链
            // 观察不得在卡面冒充「不能远程操作原线程」。
            !m2TextQualified &&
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
            // NQ 候选不展示 Desktop IPC 能力芯片；保留「适配详情」入口。
            operations={nqHistoryActive ? undefined : codexDisplay.operations}
            reconnecting={codexDisplay.reconnecting}
            identityPending={codexDisplay.identityPending}
            stale={codexState.stale}
            onOpenDetails={() => setCodexAdaptOpen(true)}
          />
          {/* 2026-10-28 用户裁决：只展示当前有效交互卡——当前可答组，或本机
              已发出过动作的待核对组；已答/无锚 unknown 不再有历史入口。 */}
          {codexProjectionActive && !nqHistoryActive && (
            <div data-testid="codex-dock-cards" className="contents">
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
              {inbox.pending.map((p) => {
                const marker = pendingCollapseKey(p.requestKey, p.contextToken);
                const collapsed = pendingIsCollapsed(p.requestKey, p.contextToken);
                return (
                  <div
                    key={`codex-pending-${session.id}-${p.requestKey}`}
                    ref={(el) => {
                      // T4-A：展开后焦点回该卡（最近一次展开的请求）。
                      if (el && justExpandedMarker.current === marker) {
                        justExpandedMarker.current = null;
                        el.focus();
                      }
                    }}
                    tabIndex={-1}
                  >
                    {/* T4-B：hidden 只切换可见性——卡片父子链稳定，同页收起/
                        展开不重挂载（草稿、题号、在途状态保留）。 */}
                    <div hidden={collapsed}>
                      <PendingRequestCard
                        sessionId={session.id}
                        request={p}
                        writeLocked={codexState.stale}
                        onLocalSkip={
                          p.kind === "user_input" || codexState.stale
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
                          // T4-A：收起后焦点移到可见的展开入口（不落在被隐藏节点上）。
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
                        <span className="underline">{i18n.t("mobile.codex.async.openGroup")}</span>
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
          {!nqHistoryActive && (
            <CodexQueuePanel
              key={`codex-queue-${session.id}`}
              sessionId={session.id}
              refreshSignal={queueTick}
              onQueueStateChanged={bumpSendInfo}
              onEditDraft={enqueueEditDraft}
              draftRevision={draftTextRevision}
              keepEditDraftOnUnmount
              disconnected={codexState.stale || codexState.availability === "unavailable"}
              // 原生队列第一阶段不提供停止回合（任务墙 §3：不支持停止/审批/问答）。
              turnControl={appForm && nqSendInfo === null ? codexTurnControl : undefined}
            />
          )}
          {!codexProjectionActive && !isSummary && !appForm && !dshQuestionInstance && (
            <QuestionCard key={`question-${session.id}`} session={session} fontScale={fontScale} />
          )}
        </>
      ) : appForm ? (
        // App 会话尚无投影：如实显示"连接中"并仍可查看/管理本设备未派发的 Tuvis 本地待发项，
        // **不回退终端屏读卡**。
        <>
          <p
            data-testid="codex-connecting"
            className="rounded-xl border border-[var(--bd)] bg-[var(--cd)] px-3 py-2 text-xs text-[var(--mut)]"
          >
            {i18n.t("mobile.codex.ops.connecting")}
          </p>
          {!nqHistoryActive && (
            <CodexQueuePanel
              key={`codex-queue-${session.id}`}
              sessionId={session.id}
              refreshSignal={queueTick}
              onQueueStateChanged={bumpSendInfo}
              onEditDraft={enqueueEditDraft}
              draftRevision={draftTextRevision}
              keepEditDraftOnUnmount
              disconnected
            />
          )}
        </>
      ) : (
        // ZCode：原生 pending 只在 `ZcodeControlPanel` 里渲染（R1）；旧终端问答卡
        // 一律不挂载——它不是原生降级卡，残留只会与官方卡并存。
        !isSummary &&
        !isZcodeSession &&
        !dshQuestionInstance && (
          <QuestionCard key={`question-${session.id}`} session={session} fontScale={fontScale} />
        )
      )}
      {/* 2026-10-08 子 agent chip：与 ModeBar 同一行（flex-wrap 兄弟），生命周期
          解耦——mode 视图失败/unsupported 时 chip 仍活，反之亦然（spec §6）。
          finished 不挂载（idle 不拦：claude 后台 agent 可在主会话 idle 时仍在跑）；
          其余状态的空态裁决交给数据（list 为 null/无 running 项 → 不渲染）。
          观察台 T5：chip 改纯展示，名单由上方 subagentList 单一数据源下发
          （拉取不再自持），点击直达详情对话框（§二.4）。 */}
      <div data-testid="status-row" className="flex flex-wrap items-center gap-2">
        {!appForm && <ModeBar key={`mode-${session.id}`} session={session} />}
        {session.status !== "finished" && (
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
            className="inline-flex shrink-0 items-center gap-1.5 rounded-full border border-blue-500/70 bg-blue-50 px-2.5 py-1 text-xs font-medium text-blue-700 transition-colors hover:bg-blue-100 focus-visible:ring-2 focus-visible:ring-blue-500 focus-visible:outline-none disabled:opacity-50 dark:border-blue-400/60 dark:bg-blue-400/10 dark:text-blue-300 dark:hover:bg-blue-400/20"
          >
            <ExternalLink aria-hidden="true" size={12} />
            {i18n.t("mobile.console.open")}
          </button>
        )}
        {dshQuestionInstance && (
          <DshSessionSettings
            key={JSON.stringify([dshQuestionInstance, session.id])}
            instanceId={dshQuestionInstance}
            sessionId={session.id}
            refreshTick={refreshTick}
            running={dshTurnControl.running}
            history={dshModelSummary}
          />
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
    </div>
  ) : null;

  // ===== 发送区（T7.2 集成，2026-10-25）=====
  // **ZCode 会话挂统一控制面板**，不再挂旧终端 composer：
  // - 旧 composer 的 ZCode 档只是 A5 的只读占位（控制未接上时发送恒禁用），B 包接上
  //   官方连接后由本面板接管写面；旧 `/session-send`、无头 CLI、终端按键对 ZCode
  //   一律不可达（面板只 POST `/m/api/v1/zcode/actions`）；
  // - 阅读链与发送区解耦：面板自己的连接/会话 GET 失败只影响控制区（就地原因），
  //   正文/文件/子 agent 这条既有读取链完全不受影响（本页照常渲染）；
  // - 非 ZCode 会话逐字走原 MessageComposer（零回归）。
  // 两处布局分支（分屏对话列 / 正文列）共用同一份选择逻辑，钥匙前缀互异。
  // **AX 通道下不看 Desktop IPC 的投影状态**（2026-11-28）。
  //
  // `codexState` 是 Desktop IPC 通道的投影；`stale` / `unavailable` 描述的是
  // **IPC 是否连着**，与 macOS AX 通道无关。AX 通道由 `send-info` 的
  // `route: "desktop_ax"` 单独申报，若这里仍按 IPC 状态判"桌面端未连接"，
  // 手机端会在本地直接禁用输入框——AX 通道永远走不到（实测就是这个问题）。
  //
  // 判据放在 `MessageComposer` 内部更合适（它才拿得到 `sendInfo.route`），
  // 这里保留原语义供 IPC 路径使用；AX 场景由 composer 覆盖。
  const codexDisconnected =
    appForm &&
    codexState !== null &&
    (codexState.stale === true || codexState.availability === "unavailable");
  const [composerAttachments, setComposerAttachments] = useState<ComposerAttachment[]>([]);
  const composerArea =
    session.agentType === "zcode" ? (
      <ZcodeControlPanel key={`zcode-composer-${session.id}`} sessionId={session.id} />
    ) : (
      <>
        {swapAlternateDraft && (
          <button
            type="button"
            data-testid="composer-swap-alternate-draft"
            onClick={swapAlternateDraft}
            className="mb-1 text-xs text-[var(--mut)] underline"
          >
            {i18n.t("mobile.composer.swapAlternateDraft")}
          </button>
        )}
        <MessageComposer
          editDraft={editDraft}
          editDraftKey={editDraftKey}
          onEditDraftConsumed={consumeEditDraft}
          onEnqueueEditDraft={enqueueEditDraft}
          isEditDraftConsumed={isEditDraftConsumed}
          queueOnlyBySession={queueOnlyBySession}
          onQueueOnlyChange={onQueueOnlyChange}
          attachments={composerAttachments}
          onAttachmentsChange={setComposerAttachments}
          draftText={draftText}
          draftTextRevision={draftTextRevision}
          freezeDraftForSend={freezeDraftForSend}
          draftHostEpoch={draftHostEpoch}
          draftUiaScopeKey={draftUiaScopeKey}
          onDraftTextChange={changeDraftText}
          key={`composer-${session.agentType}-${session.dshInstanceId ?? ""}-${session.id}`}
          session={session}
          onQueueChanged={bumpQueue}
          onUiaDelivered={onUiaDelivered}
          onSendHistoryRefresh={refreshSendHistory}
          onSendGate={setCodexSendGate}
          onSendInfo={onCodexSendInfo}
          onInteractionRoute={handleInteractionRoute}
          conversationTarget={conversationTarget}
          showConversation={nativeConversation}
          nativeProcessFold={nativeProcessFold}
          onNativeSnapshot={handleNativeSnapshot}
          refreshSendInfoSignal={sendInfoTick}
          disableTerminalProbes={appForm}
          allowLocalDraft={appForm}
          codexDisconnected={codexDisconnected}
          onPreviewAttachment={previewStagedAttachment}
          // 原生队列第一阶段不提供停止回合（任务墙 §3：不支持停止/审批/问答）。
          turnControl={appForm && nqSendInfo === null ? codexTurnControl : undefined}
          dshTurnControl={session.agentType === "dsh" ? dshTurnControl : undefined}
        />
      </>
    );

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
          {codex.loadedMessages.length === 0 ? (
            codexState.contentState === "ready" ? (
              <p className="py-16 text-center text-sm text-[var(--mut)]">
                {i18n.t("mobile.detail.noMessages")}
              </p>
            ) : null
          ) : (
            // 消息正文走既有 renderMarkdown / renderLinkifiedText：文件池已知路径
            // 继续可点（不新增 basename 推断）；附件卡片复用同一个 openFile。
            // 列表以 loadedMessages 为准（Task 5：尾窗 + 已合并更早页，最新在最后），
            // 翻页合并后自然出现，不在这里另造无界「加载更多」循环（Task 7 拥有
            // 有界查找，且 Task 5 没有终点信号）。
            // 注意（2026-11-12 布局重构）：消息列所在的对话子树现在**跨布局稳定挂载**——
            // split/split-h/fullscreen 切换只增删分屏把手与文件窗格，不卸载消息列，
            // 草稿、附件与原生面板状态因此跨布局保留（复审曾要求的后续项已落地）。
            <ul className="space-y-2 pb-4">
              {codex.loadedMessages.map((m) => {
                const ctx = artifactContexts.get(m.id);
                const hasArtifacts = (m.artifacts?.length ?? 0) > 0;
                // 服务端预算可能把附件全部省略：此时仍需渲染消息级提示（组件内判空）
                const hasOmittedArtifacts = (m.omittedArtifactCount ?? 0) > 0;
                const isUser = m.role === "user";
                return (
                  <li
                    key={m.id}
                    data-testid={`codex-msg-${m.id}`}
                    data-message-id={m.id}
                    data-role={m.role}
                    data-kind={m.kind}
                    className={`${
                      isUser ? "flex flex-col items-end" : "flex flex-col items-start"
                    } data-[jump-hit=true]:rounded-xl data-[jump-hit=true]:bg-amber-500/10 data-[jump-hit=true]:ring-2 data-[jump-hit=true]:ring-amber-500/70`}
                  >
                    {m.interactionAnswers && m.interactionAnswers.length > 0 ? (
                      <AnswerBubble answers={m.interactionAnswers} messageId={m.id} />
                    ) : null}
                    {m.text !== "" && (
                      <div
                        className={
                          isUser
                            ? "max-w-[85%] rounded-2xl bg-[var(--btnp)]/15 px-3 py-2 text-sm text-[var(--tx)]"
                            : "max-w-[85%] rounded-2xl bg-[var(--cb)]/60 px-3 py-2 text-sm text-[var(--tx)]"
                        }
                      >
                        {m.role === "user" || m.role === "assistant" ? (
                          <div className="md-body">{renderMarkdown(m.text)}</div>
                        ) : (
                          <div className="whitespace-pre-wrap">{renderLinkifiedText(m.text)}</div>
                        )}
                      </div>
                    )}
                    {(hasArtifacts || hasOmittedArtifacts) && ctx !== undefined && (
                      <div className="mt-1 w-full">
                        <ProjectedArtifacts
                          message={m}
                          context={ctx}
                          openFile={openFile}
                          images={artifactImages}
                          onOpenFilePanel={showFilePanel}
                        />
                      </div>
                    )}
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      )}
      {/* 总结模式提示行（Bug 8）：仅总结模式且有可折叠过程消息时出现。
          原生投影取代通用消息源时，通用折叠控件一并隐藏，不得操作隐藏源 */}
      {!codexProjectionBody &&
        !nativeConversation &&
        isSummary &&
        toggleableMessages.length > 0 && (
          <div
            data-testid="summary-banner"
            className="mb-2 flex items-center gap-2 rounded-lg bg-[var(--btnp)]/10 px-3 py-2 text-xs text-[var(--tx)]"
          >
            <span>{i18n.t("mobile.detail.summaryBanner", { count: collapsedCount })}</span>
            <span className="ml-auto flex shrink-0 gap-1">
              {collapsedCount > 0 && (
                <button
                  type="button"
                  data-testid="expand-all"
                  onClick={expandAll}
                  className="rounded-full bg-[var(--btnp)]/20 px-2 py-0.5 text-xs text-[var(--tx)]"
                >
                  {i18n.t("mobile.detail.expandAll")}
                </button>
              )}
              {collapsedCount < toggleableMessages.length && (
                <button
                  type="button"
                  data-testid="collapse-all"
                  onClick={collapseAll}
                  className="rounded-full bg-[var(--cb)] px-2 py-0.5 text-xs text-[var(--mut)]"
                >
                  {i18n.t("mobile.detail.collapseAll")}
                </button>
              )}
            </span>
          </div>
        )}
      {!nativeConversation && loading && messages === null && (
        <p className="py-16 text-center text-sm text-[var(--mut)]">
          {i18n.t("mobile.detail.loading")}
        </p>
      )}
      {error && (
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
      {/* 「加载更早消息」置于列表**最上方**（2026-09-16 用户裁决）：语义是
          「往前翻到头再加一段更早的」，与阅读方向一致；此前放在列表末尾，
          与「更早」的空间直觉相反。F9：Codex 投影激活时隐藏（通用消息源
          不在显示面；「跳到最新」仅滚动语义不受影响） */}
      {nativeRoute && (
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
          {messages.map((m) => {
            const collapsed = isCollapsed(m);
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
              renderBody(m)
            ) : m.blocks?.length ? (
              <div>
                {m.blocks.map((block, index) => {
                  if (block.kind === "text")
                    return (
                      <div key={index} className="whitespace-pre-wrap">
                        {renderLinkifiedText(block.text)}
                      </div>
                    );
                  const item = mediaByRef.get(block.refId);
                  return item ? renderMedia(item) : null;
                })}
              </div>
            ) : (
              <>
                {renderBody(m)}
                {inlineMedia.map(renderMedia)}
              </>
            );
            return (
              <li
                key={m.seq}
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
                      ? "max-w-[85%] rounded-2xl rounded-br-sm border border-[var(--cb)] bg-[var(--bub)] px-3 py-2"
                      : "w-full rounded-2xl rounded-bl-sm border border-[var(--cb)] bg-[var(--cbg)] px-3 py-2"
                  }
                >
                  {toggleable ? (
                    <>
                      <button
                        type="button"
                        data-testid={`msg-${m.seq}-toggle`}
                        aria-expanded={!collapsed}
                        onClick={() => toggleCollapsed(m)}
                        className="-mx-1 flex w-[calc(100%+8px)] items-center gap-1 rounded-lg px-1 py-0.5 text-left text-xs text-[var(--mut)] hover:bg-[var(--cb)]/60 dark:hover:bg-[var(--btnp)]"
                      >
                        {collapsed ? <ChevronRight size={13} /> : <ChevronDown size={13} />}
                        <span className="truncate">{collapsedLabel(m)}</span>
                      </button>
                      {!collapsed && <div className="mt-1">{body}</div>}
                    </>
                  ) : (
                    body
                  )}
                  {deliveries.map(renderMedia)}
                </div>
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

  // 顶栏 sheet bar（审查 S5 唯一实例裁决）：sheet 两钮 + 布局切换器 + 关闭。
  // 原 FilePanel / FilePreview / SubagentDetail 内部的切换器/关闭钮全部不再渲染。
  // split/split-h 时位于预览窗格顶部、fullscreen 时位于浮层顶部——同一份 JSX
  // 两处落点，任一时刻只渲染一处（唯一实例不变）
  const sheetBar = preview ? (
    <div
      data-testid="sheet-bar"
      className="flex shrink-0 items-center gap-2 border-b border-[var(--cb)] bg-[var(--cbg)] px-3 py-2"
    >
      <button
        type="button"
        data-testid="sheet-tab-files"
        aria-pressed={preview.sheet === "files"}
        onClick={() => switchSheet("files")}
        className={`shrink-0 rounded-full px-2.5 py-1 text-xs ${
          preview.sheet === "files"
            ? "bg-violet-600 text-white dark:bg-violet-400"
            : "bg-[var(--cb)] text-[var(--mut)] hover:text-[var(--tx)]"
        }`}
      >
        {i18n.t("mobile.detail.tabFiles")}
      </button>
      {subagentsShown && (
        <button
          type="button"
          data-testid="sheet-tab-subagents"
          aria-pressed={preview.sheet === "subagents"}
          onClick={() => switchSheet("subagents")}
          className={`shrink-0 rounded-full px-2.5 py-1 text-xs ${
            preview.sheet === "subagents"
              ? "bg-violet-600 text-white dark:bg-violet-400"
              : "bg-[var(--cb)] text-[var(--mut)] hover:text-[var(--tx)]"
          }`}
        >
          {i18n.t("mobile.detail.tabSubagents", { count: runningCount })}
        </button>
      )}
      {/* 布局切换器：仅「文件」sheet 显示——子 Agent sheet 是两层级导航（清单 →
          详情），无分屏布局可切（2026-10-09 用户裁决）；关闭钮两 sheet 恒有 */}
      <span className="ml-auto flex shrink-0 items-center gap-1">
        {preview.sheet === "files" && (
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
        truncated={fileTruncated}
        scope={fileScope}
        loading={fileLoading}
        onScopeChange={setFileScope}
        onOpenFile={openFileFromList}
        onLocate={codexProjectionBody ? locateFromPanel : undefined}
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
  const sheetContent = preview ? (
    preview.open.kind === "file" ? (
      <FilePreview
        session={session}
        filePath={preview.open.path}
        mediaRefId={preview.open.mediaRefId}
        stagedAttachmentId={preview.open.stagedAttachmentId}
        mode={preview.mode}
        fontScale={fontScale}
        refreshKey={preview.openSeq}
        onBack={preview.backToList ? backToBoard : undefined}
        onLocate={
          codexProjectionBody && openFilePath !== null
            ? () => locateFileInMessages(openFilePath)
            : undefined
        }
      />
    ) : subagentDetailId !== null ? (
      <SubagentDetail
        key={`subagent-detail-${session.id}-${subagentDetailId}`}
        session={session}
        subagentId={subagentDetailId}
        subagentName={subagentList?.find((s) => s.id === subagentDetailId)?.name ?? null}
        running={subagentList?.find((s) => s.id === subagentDetailId)?.status === "running"}
        statusUnknown={subagentList?.find((s) => s.id === subagentDetailId)?.status === "unknown"}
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

  return (
    <div
      data-viewport={viewportKind}
      className="flex h-dvh flex-col bg-[var(--pg)] text-[var(--tx)]"
    >
      <header className="flex shrink-0 items-center gap-2 border-b border-[var(--cb)] px-3 py-2">
        <button
          type="button"
          data-testid="detail-back"
          aria-label={i18n.t("mobile.detail.backToBoard")}
          onClick={onBack}
          className="shrink-0 rounded-full p-1 text-[var(--mut)] hover:bg-[var(--cb)] dark:hover:bg-[var(--btnp)]"
        >
          <ArrowLeft size={18} />
        </button>
        <span className="min-w-0 flex-1">
          <span className="block truncate text-sm font-semibold text-[var(--tx)]">
            {session.projectName}
          </span>
          <span className="block truncate text-xs text-[var(--mut)]">
            {i18n.t(TOOL_LABEL_KEYS[session.agentType])}
            {session.title ? ` · ${session.title}` : ""}
          </span>
        </span>
        {/* 状态点（与看板卡片同语义：waiting 附加呼吸动画） */}
        <span
          className={`inline-block h-2.5 w-2.5 shrink-0 rounded-full ${STATUS_DOT_COLOR[session.status]} ${
            session.status === "waiting" ? "animate-pulse" : ""
          }`}
        />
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
        {/* 字号档位（2026-09-16 用户裁决）：面板按钮旁，作用于正文与预览内容 */}
        <select
          data-testid="font-scale-select"
          aria-label={i18n.t("mobile.detail.fontScale")}
          title={i18n.t("mobile.detail.fontScale")}
          value={String(fontScale)}
          onChange={(e) => setFontScale(Number(e.target.value))}
          className="shrink-0 rounded-md border border-[var(--cb)] bg-transparent px-1 py-0.5 text-xs text-[var(--mut)]"
        >
          {FONT_SCALES.map((v) => (
            <option key={v} value={String(v)}>
              {Math.round(v * 100)}%
            </option>
          ))}
        </select>
        {/* 布局切换器唯一实例已上收顶栏 sheet bar（T1 审查 S5 裁决：预览区 sheet 化后
            顶栏持有唯一切换器/关闭钮，预览页头不再各自挂载） */}
        <button
          type="button"
          data-testid="detail-refresh"
          aria-label={i18n.t("mobile.detail.refresh")}
          onClick={retry}
          className="shrink-0 rounded-full p-1 text-[var(--mut)] hover:bg-[var(--cb)] dark:hover:bg-[var(--btnp)]"
        >
          <RotateCw size={15} />
        </button>
      </header>

      {/* 预览区（T1 sheet 化）：split/split-h 内联分屏（可拖分隔条）——右/下窗格 =
          顶栏 sheet bar + [看板 ┃ 内容] 主从两栏；fullscreen 全屏浮层——顶栏在浮层
          顶部，看板与内容互斥（既有语义保留）。看板二选一：FilePanel（files sheet）/
          SubagentList（subagents sheet）；内容三选一：FilePreview / SubagentDetail /
          空态提示 */}
      {preview?.mode === "split" || preview?.mode === "split-h" ? (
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
            style={preview.mode === "split" ? { minHeight: SPLIT_CONVERSATION_MIN_PX } : undefined}
          >
            {bookmarkBar}
            {/* Task 7 定位状态条（搜索/命中/未命中/失败；失败可重试、可返回原预览） */}
            {jumpBanner}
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
              {dshQuestionCard}
            </MessageScrollArea>
            {cardDock}
            {composerArea}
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
            <div
              data-testid="preview-shell"
              data-sheet={preview.sheet}
              data-open={preview.open.kind}
              data-mode={preview.mode}
              className="flex h-full min-h-0 flex-col"
            >
              {/* 顶栏 sheet bar（唯一实例：sheet 钮 + 布局切换器 + 关闭）。
                布局切换器控制预览窗格的停靠方式（dock 在对话旁 / 全屏覆盖）；
                窗格内部两个 sheet 均为**两层级导航**（2026-10-09 用户裁决：看板与
                详情/预览互斥单栏，不做窗格内分屏——46/54 双栏太窄） */}
              {sheetBar}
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
          </div>
        </div>
      ) : (
        <div className="flex min-h-0 flex-1 flex-col">
          {bookmarkBar}
          {/* Task 7 定位状态条（与分屏分支同构） */}
          {jumpBanner}
          {/* 审批/问答/模式三卡 2026-10-04 起停靠在消息区下方（cardDock，与分屏
              分支同构）——原「紧贴 messageArea 上方」的挂载注释（M8 Task 12 红卡
              刷新机制 / M9R P3 钥匙防线 / 丁T1-T2 挂载门）一并迁移至 cardDock 定义处 */}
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
            {dshQuestionCard}
          </MessageScrollArea>
          {cardDock}
          {/* 发送输入区（M7 Task 7，W4）：**全布局态挂载**（正文 / split / split-h，
              2026-09-19 用户裁决）——分屏时对话列同样可发消息；
              send-info 拉取失败时组件自静默，不影响对话渲染；钥匙口径同上。
              T7.2：ZCode 会话改挂统一控制面板（composerArea 的选择逻辑见其定义处）；
              非 ZCode 会话的 composer 不再接收 agentType（ZCode 分支已删除）。 */}
          {composerArea}
        </div>
      )}
      {/* fullscreen = 全屏浮层（覆盖对话，关闭回到原位——sheet 状态由本组件持有）。
          顶栏 sheet bar 在浮层顶部（S5 唯一实例在全屏态的可达位）；看板与内容互斥
          单栏整宽（既有互斥语义保留） */}
      {preview?.mode === "fullscreen" && (
        <div className="fixed inset-0 z-50 flex flex-col bg-[var(--cbg)]">
          <div
            data-testid="preview-shell"
            data-sheet={preview.sheet}
            data-open={preview.open.kind}
            data-mode="fullscreen"
            className="flex min-h-0 flex-1 flex-col"
          >
            {sheetBar}
            {preview.open.kind === "none" ? (
              <div
                data-testid="sheet-board"
                className="flex min-h-0 flex-1 flex-col overflow-hidden"
              >
                {sheetBoard}
              </div>
            ) : (
              <div data-testid="sheet-content" className="min-h-0 min-w-0 flex-1">
                {sheetContent}
              </div>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
