// 新建会话 UI（T09：填写 → 核对 → 进度）。表单（工具四选 + 目录候选/手填 + 首句）
// 只做本地校验，「检查并继续」进入核对页且**不发网络**；核对页集中显示目标主机、
// 工具、完整目录与实际首句（留空 = 默认 hi），唯一创建请求由「启动会话」发出。
// 成功后 2s 轮询进度；done 且看板出现同一身份（agentType + sessionId）的真实
// Session 才复用既有导航跳详情——同名旧项/未上板一律不跳，如实提示回看板查看。
// 样式消费 mobile.css 语义 token：手机全屏单列，≥sm 收敛为居中聚焦面板（max-w
// 510px，操作区在滚动区外，窄屏不遮确认/无横向滚动）。
import { useCallback, useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import i18n from "@/i18n";
import {
  ApiError,
  createSession,
  currentHostPlatform,
  fetchCreateProjects,
  fetchCreateStatus,
  fetchSessionCreateRequestStatus,
  fetchHost,
  type CreateProjectView,
} from "./api";
import {
  createOpenCodeNativeSession,
  fetchOpenCodePolicy,
  newOpenCodeCreateRequestId,
  previewOpenCodeCreateRecovery,
  readOpenCodeCreateReceipt,
  recoverOpenCodeCreatedSession,
  type OpenCodeCreatePreview,
  type OpenCodeCreateReceipt,
} from "./opencodeNativeApi";
import { formatRelativeTime, toolLabel } from "./board-logic";
import { normalizeProjectPath } from "./board-view";
import { currentPairingEpoch, isPairingEpochCurrent } from "./pairing-epoch";
import { newActionId } from "./codexIpcApi";
import type { AgentType, Session } from "@/types/session";

/** 新建会话 v1 工具面（计划 §C11）：固定四选；其余工具不在本入口提供 */
const CREATE_TOOLS = ["claude", "codex", "kimi", "opencode"] as const;

/** 最近项目快捷 chips 上限：chips 是加速器非信息面（候选列表才是全量信息面），
 *  后端已按最近活跃降序，只取前 8 个铺顶部横滚行 */
const CREATE_RECENT_CHIPS_MAX = 8;

/** 进度轮询节奏（计划权威：2s） */
const CREATE_POLL_MS = 2000;
const CREATE_ACCEPTANCE_TIMEOUT_MS = 15_000;

/** 停滞提示阈值（评审 P1-8，2026-10-03）：后端管线总预算 90s，前端取 120s
 * （预算 + 轮询/网络裕量）仍未到终态 → 如实提示「可能异常」；**只提示不停拍**——
 * 主机进程死亡（非重启）时收不到后端 failed，靠这条把无限轮询的悬置态说破 */
const CREATE_STALLED_HINT_MS = 120_000;

/** done 后等待看板快照出现新卡的时限：超时不再等，如实提示去看板查看
 *  （不伪造 Session 字段强行跳转——快照没有就不装作有） */
const WAIT_BOARD_MS = 15_000;

/** 四个真实进度相（顺序 = 用户可见步骤顺序；只按状态回执点亮相，不造百分比） */
const CREATE_PHASE_ORDER = [
  "opening_terminal",
  "dialog_handling",
  "injecting_first",
  "waiting_materialize",
] as const;

type CreatePhaseStep = (typeof CREATE_PHASE_ORDER)[number];
type CreateStep = "form" | "review";
type PhaseStepState = "done" | "current" | "pending";

/** 任务相 → 用户可读文案的 i18n 键（六值全覆盖；wire 未知值回落原串展示——
 *  不渲染 undefined，formatTransition 同口径；文案渲染期经 createPhaseLabel 现取，
 *  语言切换即时生效） */
const CREATE_PHASE_LABEL_KEYS: Record<string, string> = {
  opening_terminal: "mobile.create.phaseOpeningTerminal",
  dialog_handling: "mobile.create.phaseDialogHandling",
  injecting_first: "mobile.create.phaseInjectingFirst",
  waiting_materialize: "mobile.create.phaseWaitingMaterialize",
  done: "mobile.create.phaseDone",
  failed: "mobile.create.phaseFailed",
};

/** 任务相 → 用户可读文案（渲染期现取）：键表外未知值原样回落（不渲染 undefined） */
export function createPhaseLabel(phase: string): string {
  const key = CREATE_PHASE_LABEL_KEYS[phase];
  return key !== undefined ? i18n.t(key) : phase;
}

/** 步骤状态派生（只按真实状态回执）：done = 四相全完成；未知/未回包 = 全待进行；
 *  其余按相序标「之前完成 / 当前 / 之后待进行」。绝不按时间估进度。 */
export function phaseStepState(step: CreatePhaseStep, phase: string | null): PhaseStepState {
  if (phase === "done") return "done";
  const stepIndex = CREATE_PHASE_ORDER.indexOf(step);
  const currentIndex = phase === null ? -1 : CREATE_PHASE_ORDER.indexOf(phase as CreatePhaseStep);
  if (currentIndex < 0) return "pending";
  if (stepIndex < currentIndex) return "done";
  if (stepIndex === currentIndex) return "current";
  return "pending";
}

/** POST /session-create 400 的 reasonCode → 分诊文案的 i18n 键（后端
 *  create_path::PathReject.code + 端点层三码全集（tool_unavailable /
 *  path_too_long / mkdir_failed），C10 注释登记；码不在表内 → 调用侧通用兜底文案） */
const CREATE_REJECT_LABEL_KEYS: Record<string, string> = {
  tool_unavailable: "mobile.create.rejectToolUnavailable",
  empty: "mobile.create.rejectEmpty",
  not_absolute: "mobile.create.rejectNotAbsolute",
  non_ascii_path: "mobile.create.rejectNonAscii",
  not_local_volume: "mobile.create.rejectNotLocalVolume",
  bad_windows_form: "mobile.create.rejectBadWindowsForm",
  blacklisted: "mobile.create.rejectBlacklisted",
  mkdir_failed: "mobile.create.rejectMkdirFailed",
  directory_unresolved: "mobile.create.rejectDirectoryUnresolved",
  path_too_long: "mobile.create.rejectPathTooLong",
};

function createFailureLabel(reasonCode: string, reason?: string | null): string {
  // 目录不可解析时后端只有固定的英文描述，黑名单等现场信息仍优先保留。
  if (reasonCode !== "directory_unresolved" && reason != null) return reason;
  const key = CREATE_REJECT_LABEL_KEYS[reasonCode];
  return key ? i18n.t(key) : i18n.t("mobile.create.rejectFallback", { code: reasonCode });
}

function createProgressDetail(phase: string, detail: string | null) {
  return phase === "failed" && detail?.startsWith("CREATE_DIRECTORY_CHANGED:")
    ? i18n.t("mobile.create.directoryChangedBeforeLaunch")
    : detail;
}

/** 黄字（表单/核对共用文案，≥1 语义）的 i18n 键：选中/创建的工具在该目录已有
 *  活跃会话，多实例下后续消息路由可能混淆——只提示不拦截（与配对不确定信号分层） */
const ACTIVE_HINT_KEY = "mobile.create.activeHint";

/** Windows 手填形态提示判据：盘符前缀但非 `X:\` 形态（如 C:/ 或 C:）。
 *  仅提示不拦截——服务端权威校验（400 bad_windows_form） */
function needsWindowsFormHint(path: string): boolean {
  return /^[a-zA-Z]:(?!\\)/.test(path);
}

/** chips 两态类（镜像 Board 的 chipCls 口径；仓内惯例组件内联同款，不建共享模块） */
const recentChipCls = (on: boolean) =>
  on
    ? "shrink-0 rounded-full bg-[var(--btnp)] px-3 py-1 text-xs font-medium text-[var(--btnpt)]"
    : "shrink-0 rounded-full border border-[var(--cb)] bg-[var(--cbg)] px-3 py-1 text-xs text-[var(--mut)]";

/** chips 展示名 = 路径末段（\ 与 / 双分隔切，兜底原串）；完整路径放 title/aria-label */
function recentChipLabel(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}

/** 最近项目快捷 chips（纯展示）：置顶加速器行，点一下即选中候选/灌入手填框 */
function RecentProjectChips({
  projects,
  selectedPath,
  manualMode,
  onPick,
}: {
  projects: CreateProjectView[];
  selectedPath: string | null;
  manualMode: boolean;
  onPick: (p: CreateProjectView) => void;
}) {
  return (
    <div
      role="group"
      aria-label={i18n.t("mobile.create.recentChipsAria")}
      data-testid="create-recent-chips"
      className="mb-4 flex gap-2 overflow-x-auto pb-1"
    >
      {projects.map((p, i) => {
        // 选中权威在候选选中态：手填态一律不亮（避免与输入框双高亮歧义）
        const on = !manualMode && selectedPath === p.path;
        return (
          <button
            key={p.path}
            type="button"
            data-testid={`create-recent-chip-${i}`}
            title={p.path}
            aria-label={p.path}
            aria-pressed={on}
            onClick={() => onPick(p)}
            className={`${recentChipCls(on)} max-w-[12rem] truncate`}
          >
            {recentChipLabel(p.path)}
          </button>
        );
      })}
    </div>
  );
}

/** 黄字提示块（表单/核对/进度回执共用，文案唯一出处） */
function ActiveHint() {
  return (
    <p
      data-testid="create-active-hint"
      className="mb-3 rounded-[var(--rr)] bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-400"
    >
      {i18n.t(ACTIVE_HINT_KEY)}
    </p>
  );
}

/** 四相进度条：仅按真实状态回执标 done/current/pending；不显示百分比、不计时推算 */
function PhaseSteps({ phase }: { phase: string | null }) {
  const dotCls = (state: PhaseStepState) =>
    state === "done"
      ? "border-green-600 bg-green-600 text-white dark:border-green-400 dark:bg-green-400 dark:text-black"
      : state === "current"
        ? "border-[var(--btnp)] bg-[var(--btnp)] text-[var(--btnpt)]"
        : "border-[var(--cb)] bg-[var(--cbg)] text-[var(--mut)]";
  return (
    <ol
      data-testid="create-phase-steps"
      aria-label={i18n.t("mobile.create.phaseStepsAria")}
      className="mb-4 space-y-1.5"
    >
      {CREATE_PHASE_ORDER.map((p, i) => {
        const state = phaseStepState(p, phase);
        return (
          <li
            key={p}
            data-testid={`create-phase-step-${p}`}
            data-state={state}
            aria-current={state === "current" ? "step" : undefined}
            className="flex items-center gap-2 text-xs"
          >
            <span
              aria-hidden
              className={`flex h-5 w-5 flex-none items-center justify-center rounded-full border text-[10px] ${dotCls(state)}`}
            >
              {state === "done" ? "✓" : i + 1}
            </span>
            <span
              className={
                state === "current"
                  ? "font-medium text-[var(--tx)]"
                  : state === "done"
                    ? "text-[var(--tx)]"
                    : "text-[var(--mut)]"
              }
            >
              {createPhaseLabel(p)}
            </span>
          </li>
        );
      })}
    </ol>
  );
}

interface CreateSessionSheetProps {
  /** P8d 受管工具名单（Board host 载荷透传）：null = host 未到（不猜全量，
   *  四工具全可点——对齐 Board chips 的竞态口径） */
  enabledTools: Set<string> | null;
  /** 安装探测名单（P1-9，2026-10-03）：null = host 未到（同 enabledTools 竞态
   *  口径不猜）；非 null 时未安装工具置灰并标「未安装」——服务端 400
   *  tool_unavailable 兜底仍在（两道口径同源 tool_installed，不会漂移） */
  installedTools: Set<string> | null;
  /** 看板快照（Board data.sessions）：done 后等新卡上板再跳转的数据源；
   *  Board 的 SSE/轮询驱动它更新，本组件零额外轮询 */
  boardSessions: Session[];
  /** 当前已配对主机名（Board host 载荷透传，不二次拉取）：核对页目标主机展示。
   *  null/缺席 = 未知 → 显示中性「已配对主机」，不编造名称 */
  hostName?: string | null;
  /** 核对时绑定的持久主机身份；请求不得以当前 origin/凭据代替。 */
  hostId?: string | null;
  /** 既有导航复用（App.setSelected）：done + 看板见新卡时以真实 Session 调用，
   *  不新造路由。缺省（Board 测试等旧用法）时只关闭不跳转 */
  onOpenSession?: (session: Session) => void;
  /** 创建动作开始后通知 Board 只隐藏不卸载；显式回表单才结束持有。 */
  onActivityChange?: (active: boolean) => void;
  onClose: () => void;
  visible?: boolean;
}

export default function CreateSessionSheet({
  enabledTools,
  installedTools,
  boardSessions,
  hostName,
  hostId,
  onOpenSession,
  onActivityChange,
  onClose,
  visible = true,
}: CreateSessionSheetProps) {
  // ---- 步骤（填写 / 核对）：进度态由 taskId !== null 判定，不占 step ----
  const [step, setStep] = useState<CreateStep>("form");
  const [openCodeLocked, setOpenCodeLocked] = useState(false);
  const [nativeRecovery, setNativeRecovery] = useState(() => readStoredOpenCodeRequest() !== null);
  const returnToEdit = useCallback(() => setStep("form"), []);
  /** 进入核对页时冻结的目标 hostId；后续同名 origin 换绑不得改写到新主机。 */
  const [reviewHostId, setReviewHostId] = useState<string | null>(null);
  // ---- 表单态（重试/取消/返回编辑时全部保留——重填成本高的项不清） ----
  const [tool, setTool] = useState<AgentType | null>(null);
  // null = 候选拉取中；[] + projectsFailed = 拉取失败/403（静默降级手填，不阻塞表单）
  const [projects, setProjects] = useState<CreateProjectView[] | null>(null);
  const [projectsFailed, setProjectsFailed] = useState(false);
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [manualMode, setManualMode] = useState(false);
  const [manualPath, setManualPath] = useState("");
  const [firstMessage, setFirstMessage] = useState("");
  // 提交中（仅核对页「启动会话」期间）：同步闩 createInFlightRef 防双击/Enter 重复请求
  const [submitting, setSubmitting] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  // 中性提示（停止跟踪等），与红色错误分列——用户须能区分「出错」与「如实告知」
  const [notice, setNotice] = useState<string | null>(null);
  // 相对时长基准时钟：面板为瞬态界面，挂载时取一次即可（react-hooks/purity：
  // 禁止渲染期直接调 Date.now，Board 同模式）
  const [now] = useState(() => Date.now());

  // ---- 进度态（taskId 非 null 即进度视图；终态/停止跟踪/失效回表单 = 置 null） ----
  const [taskId, setTaskId] = useState<number | null>(null);
  const [requestId, setRequestId] = useState<string | null>(null);
  const [resolvedRequestId, setResolvedRequestId] = useState<string | null>(null);
  /** C05：跟踪中曾被用户关闭 Sheet（主动离场）。此后终态只结算原请求，不再抢导航
   *  ——包括用户稍后重开查看时（重开只展示真实状态与手动入口）。新一轮创建或
   *  显式回表单时复位。 */
  const [dismissedWhileTracking, setDismissedWhileTracking] = useState(false);
  const [receiptYellow, setReceiptYellow] = useState(false); // 回执 hasActiveSession 黄字
  const [phase, setPhase] = useState<string | null>(null);
  const [detail, setDetail] = useState<string | null>(null);
  const [sessionId, setSessionId] = useState<string | null>(null);
  /** C-8：状态回执里的已证实启动归属来源。null = 归属未证明——即使相位是 done
   *  也不得自动导航（后端已降级，前端再守一道，防旧后端/坏回执）。 */
  const [launchAttribution, setLaunchAttribution] = useState<string | null>(null);
  /** C-7：最后已证的非终态阶段（失败/待核对时保留进度条位置，不把「未知」画成
   *  「全未开始」）。只在真实回执推进时更新。 */
  const [lastPhase, setLastPhase] = useState<string | null>(null);
  /** C-7：后端回执自报「结果待核对」（可能已起窗/已写首句，但未被权威确认）。
   *  与 `acceptanceUnknown`（POST 回执丢失）分列：两者都禁止普通重试与自动导航。 */
  const [outcomeUncertain, setOutcomeUncertain] = useState(false);
  /** 主机平台（/host 只读自取）：新建会话依赖 Windows 终端起窗能力——已知非
   *  Windows 时在提交前如实呈现不支持，不让用户走完表单才在管线里失败。 */
  const [hostPlatform, setHostPlatform] = useState<string | null>(null);
  /** C05：宿主规范化实际目录（status 回传）；用于 done 后按真实路径上板。 */
  const [hostPath, setHostPath] = useState<string | null>(null);
  const [noTask, setNoTask] = useState(false);
  // 设备失效（评审修复④）：进度轮询/提交遇 403 = 设备 cookie 已判废——停拍并
  // 如实告知重新配对（此前只依赖 Board 通道判废，面板内无反馈）
  const [deviceInvalid, setDeviceInvalid] = useState(false);
  // 受理未知（F07）：仅 400/409 是明确拒绝；网络异常 / 5xx / 响应丢失时浏览器
  // 无法证明请求未发出（主机可能已受理但回执丢了）——保留核对页全部目标信息，
  // 只引导回看板核对，绝不提供重试同一次创建的入口（防止重复启动）
  const [acceptanceUnknown, setAcceptanceUnknown] = useState(false);
  const [waitHint, setWaitHint] = useState(false);
  // 停滞提示（评审 P1-8）：跟踪满 CREATE_STALLED_HINT_MS 仍无终态时亮起——
  // 后端 90s 预算无前端镜像，主机进程死亡场景收不到 failed，靠此提示说破
  const [stalledHint, setStalledHint] = useState(false);
  // 本轮任务的跟踪起点（Date.now，提交成功时记）——停滞判定基准
  const startedAtRef = useRef<number | null>(null);
  // 跳转一次性闩：防 boardSessions 每拍更新期间重复触发 onOpenSession
  const navigatedRef = useRef(false);
  // 创建请求同步闩（状态更新是异步的，双击/Enter 在同一拍内必须先靠 ref 挡住）
  const createInFlightRef = useRef(false);
  const dialogRef = useRef<HTMLElement | null>(null);
  const onCloseRef = useRef(onClose);
  useEffect(() => {
    onCloseRef.current = onClose;
  }, [onClose]);

  // UI-C：模态焦点圈定、Escape 与关闭回焦。onClose 可能随父渲染换引用，
  // 通过 ref 调用避免每次父更新都重装监听器或把焦点抢回初始控件。
  useEffect(() => {
    const dialog = dialogRef.current;
    if (!visible || !dialog) return;
    const previousFocus =
      document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const focusableElements = () =>
      Array.from(
        dialog.querySelectorAll<HTMLElement>(
          'button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), a[href], [tabindex]:not([tabindex="-1"])'
        )
      ).filter((element) => element.getAttribute("aria-hidden") !== "true");
    const initial =
      dialog.querySelector<HTMLElement>('[data-testid="create-close"]') ??
      focusableElements()[0] ??
      dialog;
    initial.focus({ preventScroll: true });

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        onCloseRef.current();
        return;
      }
      if (event.key !== "Tab") return;
      const items = focusableElements();
      if (items.length === 0) {
        event.preventDefault();
        dialog.focus({ preventScroll: true });
        return;
      }
      const first = items[0];
      const last = items[items.length - 1];
      const active = document.activeElement;
      const outside = active === null || !dialog.contains(active);
      if (event.shiftKey && (active === first || outside)) {
        event.preventDefault();
        last.focus({ preventScroll: true });
      } else if (!event.shiftKey && (active === last || outside)) {
        event.preventDefault();
        first.focus({ preventScroll: true });
      }
    };
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("keydown", onKeyDown, true);
      if (previousFocus?.isConnected) previousFocus.focus({ preventScroll: true });
    };
  }, [visible]);

  useEffect(() => {
    // C05：仅「已发出原请求、正在跟踪」期间被关闭才记为主动离场。
    // 表单/核对页关闭（requestId=null）不算——Board 会直接卸载 Sheet。
    if (visible || requestId === null) return;
    setDismissedWhileTracking(true);
  }, [visible, requestId]);

  const effectivePath = manualMode ? manualPath.trim() : selectedPath;
  // 表单黄字数据源：仅候选路径有 activeTools；手填路径无数据 → 不显示（计划权威）
  const activeProject =
    !manualMode && selectedPath !== null
      ? projects?.find((p) => p.path === selectedPath)
      : undefined;
  const formYellow =
    tool !== null && activeProject !== undefined && activeProject.activeTools.includes(tool);
  // 准入复核：选中的工具可能在 host 名单晚到后失效（名单 null = 未知不猜）
  const toolBlocked =
    tool !== null &&
    ((enabledTools !== null && !enabledTools.has(tool)) ||
      (installedTools !== null && !installedTools.has(tool)));
  // C-7：平台能力门——非 Windows 主机没有终端起窗通道（生产 spawn 会 fail），
  // 必须在提交前如实呈现，不让用户走完流程才收到失败。
  const platformUnsupported =
    tool !== "opencode" && hostPlatform !== null && hostPlatform !== "windows";
  const platformUnsupportedText = platformUnsupported
    ? i18n.t("mobile.create.platformUnsupported", { platform: hostPlatform })
    : null;
  const hostPending = tool === "opencode" && !hostId?.trim();
  const canSubmit =
    !hostPending &&
    tool !== null &&
    !toolBlocked &&
    !platformUnsupported &&
    !!effectivePath &&
    !submitting;
  // 核对页的启动闸：host 名单晚到导致已选工具失效（或平台不支持）时，确认按钮
  // 必须立刻禁用并说明原因
  const reviewToolUnavailable =
    hostPending ||
    tool === null ||
    toolBlocked ||
    platformUnsupported ||
    (step === "review" && reviewHostId !== hostId);
  // macOS 原生创建允许只开窗，终端创建的空首句仍沿用默认问候。
  const optionalNativeFirst = tool === "opencode" && hostPlatform === "macos";
  const outgoingFirstMessage = firstMessage.trim() || (optionalNativeFirst ? "" : "hi");
  // 核对页只在有效路径时可达（handleReview 已拦截空路径）；TS 收窄用
  const reviewPath = effectivePath ?? "";
  const reviewHostName = hostName?.trim()
    ? hostName.trim()
    : i18n.t("mobile.create.reviewHostUnknown");
  /** C05：done 但结果自报待核对——文案层也不得承诺「自动打开」。 */
  const uncertainDone = phase === "done" && (acceptanceUnknown || outcomeUncertain);
  /** C-8：done 但缺少已证实的启动归属——后端会降级；前端防御旧后端/坏回执。 */
  const doneUnproven =
    phase === "done" && (launchAttribution === null || launchAttribution.trim().length === 0);

  // 挂载拉目录候选（days=7 计划权威）。失败口径：403（null）/网络异常/非 2xx
  // 一律静默降级为手填 + 灰字提示，不阻塞表单（fetchCreateProjects 文档约定）
  useEffect(() => {
    let alive = true;
    fetchCreateProjects(7)
      .then((p) => {
        if (!alive) return;
        if (p === null) setProjectsFailed(true); // 403 设备失效：回配对页由 Board 通道处理
        setProjects(p ? p.projects : []);
      })
      .catch(() => {
        if (!alive) return;
        setProjectsFailed(true);
        setProjects([]);
      });
    return () => {
      alive = false;
    };
  }, []);

  // 平台能力（C-7）：优先读 Board 已拉取的 /host 平台缓存（`fetchHost` 侧记录），
  // 缓存为空才自取一次（与 ArchiveBoard/FilePreview 同一只读模式——不新增宿主写，
  // 也不改 Board 的请求节奏）。失败/403/非 Windows 之外一律按「平台未知」处理：
  // 不猜、不阻塞表单（服务端仍有最终门禁）；只有已知非 Windows 才前置呈现不支持。
  useEffect(() => {
    const cached = currentHostPlatform(hostId);
    if (cached !== null) {
      setHostPlatform(cached);
      return;
    }
    let alive = true;
    fetchHost()
      .then((payload) => {
        if (!alive) return;
        setHostPlatform(payload?.host?.platform ?? null);
      })
      .catch(() => {
        /* 平台未知：不阻塞表单 */
      });
    return () => {
      alive = false;
    };
  }, [hostId]);

  /** 快捷标签点击：非手填态 = 直接选中该候选（与候选项点击同口径，黄字/已选
   *  回显天然复用）；手填态 = 只把路径灌入输入框、不切态（以候选为起点可再
   *  微调）。不清 formError/notice——点 chip 是路径操作，不该抹错误反馈 */
  const pickRecent = useCallback(
    (p: CreateProjectView) => {
      if (manualMode) {
        setManualPath(p.path);
      } else {
        setManualMode(false);
        setSelectedPath(p.path);
      }
    },
    [manualMode]
  );

  /** 表单 → 核对：只做本地校验，不发网络。字段问题用既有可读错误拦住，核对页
   *  永远不承载非法表单（工具不可用 / 路径空 / 首句超长） */
  const handleReview = useCallback(() => {
    if (submitting) return;
    if (platformUnsupported) {
      setFormError(platformUnsupportedText ?? i18n.t("mobile.create.rejectToolUnavailable"));
      return;
    }
    if (hostPending) return;
    if (tool === null || toolBlocked) {
      setFormError(i18n.t("mobile.create.rejectToolUnavailable"));
      return;
    }
    if (!effectivePath) {
      setFormError(i18n.t("mobile.create.rejectEmpty"));
      return;
    }
    // 首句预检（评审修复⑥）：与后端 MAX_SEND_CHARS 同标尺（10k）——后端超长回裸
    // bad_request（无 reasonCode），预检给可读提示且免一次必然失败的往返
    if (firstMessage.trim().length > 10000) {
      setFormError(i18n.t("mobile.create.firstMessageTooLong"));
      return;
    }
    setFormError(null);
    setNotice(null);
    setReviewHostId(hostId ?? null);
    setStep("review");
  }, [
    submitting,
    hostPending,
    tool,
    toolBlocked,
    effectivePath,
    firstMessage,
    hostId,
    platformUnsupported,
    platformUnsupportedText,
  ]);

  /** 核对 → 创建：**唯一** POST /session-create 出口。ref + state 双闩保证
   *  连点/Enter 只发一次；400/409 明确拒绝回表单保留草稿并显示可读原因；
   *  其余异常（网络/5xx/响应丢失）一律视为受理未知，不回表单、不可重试 */
  const handleCreate = useCallback(async () => {
    if (createInFlightRef.current || submitting || acceptanceUnknown) return;
    // 复核核对期间可能变化的准入/路径（host 名单晚到、平台能力、用户开新页签等），
    // 不合法回表单
    if (tool === "opencode" || reviewHostId !== hostId) return;
    if (platformUnsupported) {
      setStep("form");
      setFormError(platformUnsupportedText ?? i18n.t("mobile.create.rejectToolUnavailable"));
      return;
    }
    if (tool === null || toolBlocked) {
      setStep("form");
      setFormError(i18n.t("mobile.create.rejectToolUnavailable"));
      return;
    }
    if (!effectivePath) {
      setStep("form");
      setFormError(i18n.t("mobile.create.rejectEmpty"));
      return;
    }
    if (firstMessage.trim().length > 10000) {
      setStep("form");
      setFormError(i18n.t("mobile.create.firstMessageTooLong"));
      return;
    }
    createInFlightRef.current = true;
    const pairingEpochAtStart = currentPairingEpoch();
    const originalRequestId = newActionId();
    setRequestId(originalRequestId);
    setResolvedRequestId(null);
    // 新请求 = 新跟踪生命周期：清掉上一轮的「跟踪中关闭过」标记
    setDismissedWhileTracking(false);
    startedAtRef.current = Date.now();
    onActivityChange?.(true);
    setSubmitting(true);
    setFormError(null);
    setNotice(null);
    const controller = new AbortController();
    let acceptanceTimer: ReturnType<typeof setTimeout> | undefined;
    try {
      const r = await Promise.race([
        createSession(
          {
            tool,
            projectPath: effectivePath,
            // 首句留空时省略该键，核对页展示与宿主相同的缺省值 hi。
            ...(firstMessage.trim() ? { firstMessage: firstMessage.trim() } : {}),
            ...(reviewHostId === null ? {} : { expectedHostId: reviewHostId }),
            requestId: originalRequestId,
          },
          controller.signal
        ),
        new Promise<never>((_, reject) => {
          acceptanceTimer = setTimeout(() => {
            // 取消浏览器等待不代表取消宿主任务，后续只核对原请求。
            controller.abort();
            reject(new Error("session-create acceptance timed out"));
          }, CREATE_ACCEPTANCE_TIMEOUT_MS);
        }),
      ]);
      if (!isPairingEpochCurrent(pairingEpochAtStart)) return;
      if ("kind" in r) {
        // 400/409 是类型化返回值（业务流，非异常）——分診文案后回表单可改可重试
        setRequestId(null);
        onActivityChange?.(false);
        setStep("form");
        if (r.kind === "conflict") {
          setFormError(
            createConflictLabel(r.reasonCode) ?? i18n.t("mobile.create.conflictTaskActive")
          );
        } else if (r.kind === "host_changed") {
          setFormError(i18n.t("mobile.workspace.hostIdentityPending"));
        } else {
          // 后端 reason（定位详情，如黑名单命中段+所属表）优先于本地码表——
          // 修复批 I1：定位信息直达用户，缺省再按码表/兜底（评审建议形态）
          setFormError(
            r.reasonCode
              ? createFailureLabel(r.reasonCode, r.reason)
              : i18n.t("mobile.create.rejectGeneric")
          );
        }
        return;
      }
      // 200：进入进度态（重置上一轮终态残留）
      setAcceptanceUnknown(false);
      setReceiptYellow(r.hasActiveSession);
      setPhase(null);
      setDetail(null);
      setSessionId(null);
      setLaunchAttribution(null);
      setLastPhase(null);
      setOutcomeUncertain(false);
      setHostPath(null);
      setNoTask(false);
      setWaitHint(false);
      setStalledHint(false);
      setDeviceInvalid(false);
      navigatedRef.current = false;
      startedAtRef.current = Date.now();
      setResolvedRequestId(r.requestId ?? originalRequestId);
      setTaskId(r.taskId);
    } catch (e) {
      if (!isPairingEpochCurrent(pairingEpochAtStart)) return;
      if (e instanceof ApiError && e.status === 403) {
        // 评审修复④：设备失效在本面板可辨（cookie 判废）——如实指向重新配对
        setStep("form");
        setRequestId(null);
        onActivityChange?.(false);
        setFormError(i18n.t("mobile.create.deviceInvalid"));
      } else {
        // F07：非 400/409 的异常（网络异常 / 5xx / 响应丢失）一律「受理未知」——
        // 请求可能已送达并被主机受理，只是回执丢了；停留核对页保留工具/目录/首句
        // 供回看板对位，不自动重发、不发送首句、不提供重试同一次启动
        setStep("review");
        setAcceptanceUnknown(true);
      }
    } finally {
      clearTimeout(acceptanceTimer);
      createInFlightRef.current = false;
      setSubmitting(false);
    }
  }, [
    submitting,
    tool,
    toolBlocked,
    effectivePath,
    firstMessage,
    acceptanceUnknown,
    reviewHostId,
    hostId,
    onActivityChange,
    platformUnsupported,
    platformUnsupportedText,
  ]);

  // 原 requestId 是唯一的跨 Sheet/宿主重启核对锚；数字 taskId 只作显示兼容。
  // 受理回执丢失也继续按原 requestId 核对，绝不重建或重发首句。
  useEffect(() => {
    // POST 尚未结算时不能抢先查询：服务端可能还没落原请求账本，抢先 404
    // 既不是明确拒绝，也不能终止后续核对。
    if (requestId === null || submitting) return;
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const pairingEpochAtStart = currentPairingEpoch();
    const poll = async () => {
      let scheduleNext = true;
      if (!isPairingEpochCurrent(pairingEpochAtStart)) return;
      try {
        const r = await fetchCreateStatus(requestId, {
          expectedHostId: reviewHostId ?? "",
          tool: tool ?? "",
          projectPath: reviewPath,
        });
        if (!alive || !isPairingEpochCurrent(pairingEpochAtStart)) return;
        if ("kind" in r) {
          // 原请求可能尚在受理途中。404 只代表这一拍未查到，不是允许重建的
          // 明确失败；保留原上下文并继续按 host + requestId + tool 核对。
          setNoTask(true);
          setAcceptanceUnknown(true);
        } else if (
          !r.phase ||
          (r.requestId !== undefined && r.requestId !== requestId) ||
          (r.tool !== undefined && tool !== null && r.tool !== tool) ||
          (r.projectPath !== undefined &&
            normalizeProjectPath(r.projectPath) !== normalizeProjectPath(reviewPath))
        ) {
          // 同号新任务/异工具/异目录响应不得冒充原任务；只允许手动回看板核对。
          scheduleNext = false;
          setNoTask(true);
          setAcceptanceUnknown(true);
        } else {
          // 身份核对通过的状态回执是权威读：此前「POST 回执丢失」的未知到这里
          // 已被解除（请求确实被受理，结果以本回执为准）。
          setAcceptanceUnknown(false);
          // C-7：`uncertain` 是「结果可能已产生但未证实」的后端判据——与
          // 「POST 回执丢失」（acceptanceUnknown）分列维护；两者都禁止普通重试。
          setOutcomeUncertain(r.uncertain === true);
          setNoTask(false);
          setResolvedRequestId(r.requestId ?? requestId);
          if (r.taskId !== undefined) setTaskId(r.taskId);
          else setTaskId((current) => current ?? 0);
          setPhase(r.phase);
          setDetail(createProgressDetail(r.phase, r.detail));
          setSessionId(r.sessionId);
          // C-8：归属证据必须被消费——null 表示未证明，自动导航另有一道门。
          setLaunchAttribution(r.launchAttribution ?? null);
          // C-7：保留最后已证的非终态阶段（失败时进度条不被画成「全未开始」）。
          if (r.phase !== "done" && r.phase !== "failed") setLastPhase(r.phase);
          setHostPath(r.hostPath ?? null);
          if (r.phase === "done" || r.phase === "failed") scheduleNext = false;
        }
      } catch (e) {
        if (!isPairingEpochCurrent(pairingEpochAtStart)) return;
        if (e instanceof ApiError && e.status === 403) {
          scheduleNext = false;
          setDeviceInvalid(true);
        }
        /* 其余单拍失败：下一拍再试（不终止轮询） */
      }
      if (
        alive &&
        scheduleNext &&
        startedAtRef.current !== null &&
        Date.now() - startedAtRef.current > CREATE_STALLED_HINT_MS
      ) {
        setStalledHint(true);
      }
      if (alive && scheduleNext) timer = setTimeout(() => void poll(), CREATE_POLL_MS);
    };
    void poll();
    return () => {
      alive = false;
      if (timer) clearTimeout(timer);
    };
  }, [requestId, submitting, reviewHostId, tool, reviewPath]);

  // done + sessionId → 看板快照见**同一身份**（agentType + id）才跳：以快照里的真实
  // Session 对象复用既有导航（onOpenSession = App.setSelected），不新造路由、不伪造
  // 字段、不拿同名旧项顶替。快照未到时等 Board 的 SSE/轮询推进，至多 WAIT_BOARD_MS
  useEffect(() => {
    if (
      !visible ||
      phase !== "done" ||
      sessionId === null ||
      // C05：跟踪期间用户已主动关闭过面板 → 迟到 done 只结算原请求，不再抢导航；
      // 重开也按原请求查看（手动入口），不把用户从当前位置带走。
      dismissedWhileTracking ||
      // C05：状态回执自报「结果待核对」（uncertain）或仍处受理未知时，即使相位是
      // done 也不得自动导航——待核对只能由用户手动回看板确认，不能把未知当完成。
      acceptanceUnknown ||
      outcomeUncertain ||
      // C-8：持久 done + 已证 SID 归属都成立才跳转；归属缺失只给手动出口。
      doneUnproven ||
      resolvedRequestId !== requestId ||
      navigatedRef.current
    )
      return;
    const hit = boardSessions.find((s) => {
      if (s.agentType !== tool || s.id !== sessionId) return false;
      // C05：原提交路径与宿主规范化实际路径都接受——Windows 别名/junction 下二者
      // 可能不同（分隔符/尾斜杠形态经 normalizeProjectPath 归并；大小写差异不折叠，
      // 宁可不上板交用户手动核对，也不猜）。done 是后端已验证归属，不能仅因路径
      // 形态差异拒绝上板。
      const expected = new Set(
        [reviewPath, hostPath ?? ""]
          .map((path) => normalizeProjectPath(path))
          .filter((path) => path !== "")
      );
      return expected.has(normalizeProjectPath(s.projectPath));
    });
    if (!hit) return;
    navigatedRef.current = true;
    onActivityChange?.(false);
    onOpenSession?.(hit);
    onClose();
  }, [
    visible,
    phase,
    sessionId,
    boardSessions,
    tool,
    reviewPath,
    hostPath,
    acceptanceUnknown,
    outcomeUncertain,
    doneUnproven,
    dismissedWhileTracking,
    onActivityChange,
    onOpenSession,
    onClose,
    resolvedRequestId,
    requestId,
  ]);

  // done 后的上板等待时限：超时置如实提示（不阻断——上板晚到仍走上方 effect 跳转）
  useEffect(() => {
    if (phase !== "done" || sessionId === null) return;
    setWaitHint(false);
    const t = setTimeout(() => setWaitHint(true), WAIT_BOARD_MS);
    return () => clearTimeout(t);
  }, [phase, sessionId]);

  /** 终态/失效/停止跟踪 → 回表单（已填项保留）；msg 为中性提示（停止跟踪用）。
   *  停止跟踪只关本地视图，主机侧创建继续（无取消 API，也不宣称已取消） */
  const backToForm = useCallback(
    (msg?: string) => {
      setStep("form");
      setTaskId(null);
      setRequestId(null);
      setResolvedRequestId(null);
      onActivityChange?.(false);
      setPhase(null);
      setDetail(null);
      setSessionId(null);
      setLaunchAttribution(null);
      setLastPhase(null);
      setOutcomeUncertain(false);
      setHostPath(null);
      setNoTask(false);
      setWaitHint(false);
      setStalledHint(false);
      setDeviceInvalid(false);
      setAcceptanceUnknown(false);
      setReceiptYellow(false);
      setDismissedWhileTracking(false);
      if (msg !== undefined) {
        setFormError(null);
        setNotice(msg);
      }
    },
    [onActivityChange]
  );

  // ---- 页脚操作区（滚动区外：桌面聚焦面板/窄屏都不被内容遮挡） ----
  const secondaryBtnCls =
    "min-w-[8rem] flex-1 rounded-[var(--rr)] border border-[var(--cb)] bg-[var(--cbg)] px-3 py-2 text-sm disabled:opacity-40";
  const primaryBtnCls =
    "min-w-[8rem] flex-1 rounded-[var(--rr)] bg-[var(--btnp)] px-3 py-2 text-sm font-medium text-[var(--btnpt)] disabled:opacity-40";
  let footer: ReactNode;
  if (acceptanceUnknown || outcomeUncertain) {
    // 受理未知（F07）或结果待核对（C-7）：主入口 = 回看板核对真实结果；「关闭」
    // 是次要出口。绝不渲染 create-confirm / create-retry / 返回编辑——同一次创建
    // 可能已在主机受理或已产生会话，再次提交会生成第二个任务。只有「确定零写」
    // 的失败（outcomeUncertain=false）才允许普通重试。
    footer = (
      <div className="flex flex-wrap gap-2">
        <button
          type="button"
          data-testid="create-check-board"
          onClick={onClose}
          className={primaryBtnCls}
        >
          {i18n.t("mobile.create.checkBoard")}
        </button>
        <button
          type="button"
          data-testid="create-close-secondary"
          onClick={onClose}
          className={secondaryBtnCls}
        >
          {i18n.t("mobile.create.close")}
        </button>
      </div>
    );
  } else if (taskId === null) {
    footer =
      step === "form" ? (
        <button
          type="button"
          data-testid="create-submit"
          disabled={!canSubmit || (tool === "opencode" && openCodeLocked)}
          onClick={handleReview}
          className="w-full rounded-[var(--rr)] bg-[var(--btnp)] px-3 py-2 text-sm font-medium text-[var(--btnpt)] disabled:opacity-40"
        >
          {i18n.t("mobile.create.checkAndContinue")}
        </button>
      ) : (
        <div className="flex flex-wrap gap-2">
          <button
            type="button"
            data-testid="create-review-back"
            disabled={submitting}
            onClick={() => setStep("form")}
            className={secondaryBtnCls}
          >
            {i18n.t("mobile.create.backToEdit")}
          </button>
          <button
            type="submit"
            form="create-review-form"
            data-testid="create-confirm"
            disabled={submitting || reviewToolUnavailable}
            className={primaryBtnCls}
          >
            {i18n.t(submitting ? "mobile.create.startingCreate" : "mobile.create.confirmCreate")}
          </button>
        </div>
      );
  } else if (deviceInvalid || noTask) {
    // 未知结果（404/设备失效）优先回看板核对真实结果；重试退居次要，不引导重复启动
    footer = (
      <div className="flex flex-wrap gap-2">
        <button
          type="button"
          data-testid="create-check-board"
          onClick={onClose}
          className={primaryBtnCls}
        >
          {i18n.t("mobile.create.checkBoard")}
        </button>
        <button
          type="button"
          data-testid="create-retry"
          onClick={() => backToForm()}
          className={secondaryBtnCls}
        >
          {i18n.t("mobile.create.backRetry")}
        </button>
      </div>
    );
  } else if (phase === "failed") {
    // 到这里只剩「确定零写」的失败（可能已写的失败已被上面的 outcomeUncertain
    // 分支接管）：可按实际规则解除未决，允许普通重试。
    footer = (
      <div className="flex flex-wrap gap-2">
        <button
          type="button"
          data-testid="create-retry"
          onClick={() => backToForm()}
          className={primaryBtnCls}
        >
          {i18n.t("mobile.create.retry")}
        </button>
        <button type="button" onClick={onClose} className={secondaryBtnCls}>
          {i18n.t("mobile.create.close")}
        </button>
      </div>
    );
  } else if (phase === "done") {
    footer = (
      <button
        type="button"
        data-testid="create-check-board"
        onClick={onClose}
        className="w-full rounded-[var(--rr)] bg-[var(--btnp)] px-3 py-2 text-sm font-medium text-[var(--btnpt)]"
      >
        {i18n.t("mobile.create.checkBoard")}
      </button>
    );
  } else {
    footer = (
      <button
        type="button"
        data-testid="create-cancel"
        onClick={() => backToForm(i18n.t("mobile.create.cancelledNotice"))}
        className="w-full rounded-[var(--rr)] border border-[var(--cb)] bg-[var(--cbg)] px-3 py-2 text-sm"
      >
        {i18n.t("mobile.create.cancelTracking")}
      </button>
    );
  }

  const openCodeReview =
    step === "review" && tool === "opencode" && !!reviewHostId && reviewHostId === hostId;
  // 填写时也挂载核对器，切换目录按目标卸载旧 GET，不重挂输入框。
  const showOpenCodeFlow =
    !!hostId &&
    !!hostId.trim() &&
    (openCodeReview || (step === "form" && (tool === "opencode" || nativeRecovery)));
  return (
    <div
      data-testid="create-sheet"
      // T09 fix round 1：必须高于 T06 工作区顶栏（z-[60]）——否则 360/桌面顶栏会盖住
      // 本面板自己的标题与关闭钮。z-[70] 同时高于 Board/SessionDetail 的 z-50 浮层。
      className="fixed inset-0 z-[70] flex items-stretch justify-center bg-black/35 [font-family:var(--font-ui)] text-[var(--tx)] sm:items-center sm:p-4"
    >
      <section
        ref={dialogRef}
        tabIndex={-1}
        role="dialog"
        aria-modal="true"
        aria-labelledby="create-sheet-title"
        className="flex h-full w-full min-w-0 flex-col bg-[var(--pg)] sm:h-auto sm:max-h-[calc(100vh-2rem)] sm:max-w-[510px] sm:overflow-hidden sm:rounded-2xl sm:border sm:border-[var(--cb)] sm:bg-[var(--surface-overlay)] sm:shadow-xl"
      >
        <header className="flex flex-none items-center justify-between border-b border-[var(--cb)] px-4 py-3">
          <h2 id="create-sheet-title" className="text-base font-semibold">
            {i18n.t(
              taskId === null && step === "review"
                ? "mobile.create.reviewTitle"
                : "mobile.create.title"
            )}
          </h2>
          <button
            type="button"
            data-testid="create-close"
            aria-label={i18n.t("mobile.create.close")}
            onClick={onClose}
            className="rounded-full p-1 text-[var(--mut)] hover:bg-[var(--cb)]"
          >
            ✕
          </button>
        </header>
        {showOpenCodeFlow && (
          <OpenCodeCreateFlow
            key={JSON.stringify([hostId, reviewPath])}
            visible={visible}
            reviewing={openCodeReview}
            onLockedChange={setOpenCodeLocked}
            onNativeRecoveryChange={setNativeRecovery}
            effectivePath={reviewPath}
            firstMessage={firstMessage}
            hostId={hostId}
            boardSessions={boardSessions}
            onOpenSession={visible ? onOpenSession : undefined}
            onClose={onClose}
            disabled={reviewToolUnavailable}
            onBack={returnToEdit}
            onActivityChange={onActivityChange}
            clearDraft={() => setFirstMessage("")}
            reviewHostName={reviewHostName}
            outgoingFirstMessage={outgoingFirstMessage}
            formYellow={formYellow}
          />
        )}
        {!openCodeReview && !(nativeRecovery && showOpenCodeFlow) && (
          <>
            <div data-testid="create-body" className="min-h-0 flex-1 overflow-y-auto px-4 py-4">
              {taskId === null ? (
                step === "review" ? (
                  // ---- 核对：主机 / 工具 / 完整目录 / 实际首句；确认前零网络 ----
                  <div data-testid="create-review">
                    {acceptanceUnknown && (
                      <p
                        data-testid="create-acceptance-unknown"
                        className="mb-4 rounded-[var(--rr)] bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-400"
                      >
                        {i18n.t("mobile.create.acceptanceUnknown")}
                      </p>
                    )}
                    <p
                      data-testid="create-review-host-note"
                      className="mb-4 rounded-[var(--rr)] bg-[var(--control-fill)] px-3 py-2 text-xs text-[var(--mut)]"
                    >
                      {hostName?.trim()
                        ? i18n.t("mobile.create.reviewHostNote", { host: reviewHostName })
                        : i18n.t("mobile.create.reviewHostNoteUnknown")}
                    </p>
                    {platformUnsupportedText && (
                      <p
                        data-testid="create-platform-unsupported"
                        className="mb-3 rounded-[var(--rr)] bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-400"
                      >
                        {platformUnsupportedText}
                      </p>
                    )}
                    {reviewToolUnavailable && !platformUnsupported && (
                      <p
                        data-testid="create-review-tool-warning"
                        className="mb-3 rounded-[var(--rr)] bg-red-500/10 px-3 py-2 text-xs text-red-700 dark:text-red-400"
                      >
                        {i18n.t("mobile.create.rejectToolUnavailable")}
                      </p>
                    )}
                    <form
                      id="create-review-form"
                      data-testid="create-review-form"
                      onSubmit={(e) => {
                        e.preventDefault();
                        void handleCreate();
                      }}
                      className="space-y-3"
                    >
                      <div>
                        <div className="text-xs text-[var(--mut)]">
                          {i18n.t("mobile.create.reviewHostLabel")}
                        </div>
                        <div
                          data-testid="create-review-host"
                          className="mt-0.5 text-sm font-medium break-all"
                        >
                          {reviewHostName}
                        </div>
                      </div>
                      <div>
                        <div className="text-xs text-[var(--mut)]">
                          {i18n.t("mobile.create.reviewToolLabel")}
                        </div>
                        <div
                          data-testid="create-review-tool"
                          className="mt-0.5 text-sm font-medium"
                        >
                          {tool !== null ? toolLabel(tool) : ""}
                        </div>
                      </div>
                      <div>
                        <div className="text-xs text-[var(--mut)]">
                          {i18n.t("mobile.create.reviewDirLabel")}
                        </div>
                        {/* 完整目录逐字展示（可选中/换行，绝不只给截断单行） */}
                        <div
                          data-testid="create-review-path"
                          title={reviewPath}
                          className="mt-1 rounded-[var(--rr)] border border-[var(--cb)] bg-[var(--cbg)] px-3 py-2 [font-family:var(--font-mono)] text-xs break-all whitespace-pre-wrap select-all"
                        >
                          {reviewPath}
                        </div>
                      </div>
                      <div>
                        <div className="text-xs text-[var(--mut)]">
                          {i18n.t("mobile.create.reviewFirstMessageLabel")}
                        </div>
                        <div
                          data-testid="create-review-first-message"
                          className="mt-1 rounded-[var(--rr)] border border-[var(--cb)] bg-[var(--cbg)] px-3 py-2 text-sm break-all whitespace-pre-wrap select-all"
                        >
                          {outgoingFirstMessage}
                        </div>
                        {firstMessage.trim() === "" && (
                          <p
                            data-testid="create-review-default-first"
                            className="mt-1 text-xs text-[var(--mut)]"
                          >
                            {i18n.t("mobile.create.reviewDefaultFirst")}
                          </p>
                        )}
                      </div>
                    </form>
                    {formYellow && (
                      <div className="mt-3">
                        <ActiveHint />
                      </div>
                    )}
                  </div>
                ) : (
                  <>
                    {/* 最近项目快捷 chips：页面最顶的加速器行（进度态不渲染；候选为空
                    整节不渲染——候选区已有加载/空态文案，chips 再占位属重复） */}
                    {projects !== null && projects.length > 0 && (
                      <RecentProjectChips
                        projects={projects.slice(0, CREATE_RECENT_CHIPS_MAX)}
                        selectedPath={selectedPath}
                        manualMode={manualMode}
                        onPick={pickRecent}
                      />
                    )}
                    {notice && (
                      <p
                        data-testid="create-notice"
                        className="mb-3 rounded-[var(--rr)] bg-sky-500/10 px-3 py-2 text-xs text-sky-700 dark:text-sky-400"
                      >
                        {notice}
                      </p>
                    )}
                    {formError && (
                      <p
                        data-testid="create-error"
                        className="mb-3 rounded-[var(--rr)] bg-red-500/10 px-3 py-2 text-xs text-red-700 dark:text-red-400"
                      >
                        {formError}
                      </p>
                    )}
                    {platformUnsupportedText && (
                      <p
                        data-testid="create-platform-unsupported"
                        className="mb-3 rounded-[var(--rr)] bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-400"
                      >
                        {platformUnsupportedText}
                      </p>
                    )}

                    {hostPending && (
                      <p
                        role="status"
                        data-testid="create-host-pending"
                        className="mb-3 text-xs text-[var(--status-warn)]"
                      >
                        {i18n.t("mobile.workspace.hostIdentityPending")}
                      </p>
                    )}
                    {/* 工具四选：受管名单之外置灰标「未启用」（host.enabledTools，Board P8d
                    同源）；安装探测之外置灰标「未安装」（host.installedTools，P1-9）——
                    两名单分列，文案可辨（服务端 400 tool_unavailable 兜底统一覆盖） */}
                    <section className="mb-4">
                      <h3 className="mb-2 text-sm font-medium">
                        {i18n.t("mobile.create.sectionTools")}
                      </h3>
                      <div className="flex flex-wrap gap-2">
                        {CREATE_TOOLS.map((t) => {
                          const notEnabled = enabledTools !== null && !enabledTools.has(t);
                          const notInstalled = installedTools !== null && !installedTools.has(t);
                          const disabled = notEnabled || notInstalled;
                          const disabledLabel = notInstalled
                            ? i18n.t("mobile.create.notInstalled")
                            : i18n.t("mobile.create.notEnabled");
                          const selected = tool === t;
                          return (
                            <button
                              key={t}
                              type="button"
                              data-testid={`create-tool-${t}`}
                              disabled={disabled}
                              aria-pressed={selected}
                              onClick={() => setTool(t)}
                              className={
                                selected
                                  ? "rounded-full bg-[var(--btnp)] px-3 py-1 text-xs font-medium text-[var(--btnpt)]"
                                  : disabled
                                    ? "rounded-full bg-[var(--cb)] px-3 py-1 text-xs text-[var(--mut)] opacity-50"
                                    : "rounded-full bg-[var(--cb)] px-3 py-1 text-xs text-[var(--mut)]"
                              }
                            >
                              {toolLabel(t)}
                              {disabled && <span className="ml-1">{disabledLabel}</span>}
                            </button>
                          );
                        })}
                      </div>
                    </section>

                    {/* 目录：候选列表（path + 相对活跃时间 + 工具名）或手填切换。
                    候选是「后端已滤除不可用路径」的短名单（CreateProjectView 契约） */}
                    <section className="mb-4">
                      <h3 className="mb-2 text-sm font-medium">
                        {i18n.t("mobile.create.sectionDir")}
                      </h3>
                      {projects === null ? (
                        <p className="text-xs text-[var(--mut)]">
                          {i18n.t("mobile.create.dirLoading")}
                        </p>
                      ) : projects.length > 0 ? (
                        <ul data-testid="create-project-list" className="mb-2 space-y-1">
                          {projects.map((p, i) => (
                            <li key={p.path}>
                              <button
                                type="button"
                                data-testid={`create-project-${i}`}
                                aria-pressed={!manualMode && selectedPath === p.path}
                                onClick={() => {
                                  setManualMode(false);
                                  setSelectedPath(p.path);
                                }}
                                className={`w-full rounded-[var(--rr)] border px-3 py-2 text-left ${
                                  !manualMode && selectedPath === p.path
                                    ? "border-[var(--btnp)] bg-[var(--bub)]"
                                    : "border-[var(--cb)] bg-[var(--cbg)]"
                                }`}
                              >
                                <span className="block truncate text-sm">{p.path}</span>
                                <span className="block text-xs text-[var(--mut)]">
                                  {formatRelativeTime(p.lastActiveAt, now)} ·{" "}
                                  {p.tools
                                    .map((t) => toolLabel(t))
                                    .join(i18n.t("mobile.common.listSep"))}
                                </span>
                              </button>
                            </li>
                          ))}
                        </ul>
                      ) : (
                        <p className="mb-2 text-xs text-[var(--mut)]">
                          {projectsFailed
                            ? i18n.t("mobile.create.dirUnavailable")
                            : i18n.t("mobile.create.dirEmpty")}
                        </p>
                      )}
                      <button
                        type="button"
                        data-testid="create-manual-toggle"
                        aria-pressed={manualMode}
                        onClick={() => setManualMode((v) => !v)}
                        className={`rounded-full px-3 py-1 text-xs ${
                          manualMode
                            ? "bg-[var(--btnp)] text-[var(--btnpt)]"
                            : "bg-[var(--cb)] text-[var(--mut)]"
                        }`}
                      >
                        {i18n.t("mobile.create.manualInput")}
                      </button>
                      {manualMode && (
                        <>
                          <input
                            type="text"
                            data-testid="create-manual-input"
                            value={manualPath}
                            onChange={(e) => setManualPath(e.target.value)}
                            placeholder="X:\path\to\project"
                            className="mt-2 w-full rounded-[var(--rr)] border border-[var(--cb)] bg-[var(--cbg)] px-3 py-2 text-sm text-[var(--tx)] placeholder:text-[var(--mut)]"
                          />
                          {needsWindowsFormHint(manualPath) && (
                            <p
                              data-testid="create-win-hint"
                              className="mt-1 text-xs text-amber-600 dark:text-amber-400"
                            >
                              {i18n.t("mobile.create.winFormHint")}
                            </p>
                          )}
                        </>
                      )}
                      {!manualMode && selectedPath !== null && (
                        <p
                          data-testid="create-selected-path"
                          className="mt-1 text-xs break-all text-[var(--mut)]"
                        >
                          {i18n.t("mobile.create.selectedPath", { path: selectedPath })}
                        </p>
                      )}
                    </section>

                    {/* 首句是否有缺省值取决于实际创建通道。 */}
                    <section className="mb-4">
                      <h3 className="mb-2 text-sm font-medium">
                        {i18n.t("mobile.create.sectionFirstMessage")}
                      </h3>
                      <input
                        type="text"
                        data-testid="create-first-message"
                        placeholder={
                          optionalNativeFirst ? i18n.t("mobile.create.nativeFirstEmpty") : "hi"
                        }
                        value={firstMessage}
                        onChange={(e) => setFirstMessage(e.target.value)}
                        className="w-full rounded-[var(--rr)] border border-[var(--cb)] bg-[var(--cbg)] px-3 py-2 text-sm text-[var(--tx)] placeholder:text-[var(--mut)]"
                      />
                      <p className="mt-1 text-xs text-[var(--mut)]">
                        {i18n.t(
                          optionalNativeFirst
                            ? "mobile.create.nativeFirstOptional"
                            : "mobile.create.firstMessageHint"
                        )}
                      </p>
                    </section>

                    {formYellow && <ActiveHint />}
                  </>
                )
              ) : deviceInvalid ? (
                // 评审修复④：进度轮询/提交遇 403 = 设备 cookie 判废——停拍并如实指向
                // 重新配对（与 no_task 的「主机重启」语义分列）
                <p
                  data-testid="create-error"
                  className="rounded-[var(--rr)] bg-red-500/10 px-3 py-2 text-xs text-red-700 dark:text-red-400"
                >
                  {i18n.t("mobile.create.deviceInvalid")}
                </p>
              ) : noTask ? (
                // 404 no_task：主机重启丢了内存任务簿（或 taskId 非法）——结果**未知**，
                // 主文案用中性「待核对」（不是「失败」，也不能引导普通重试）。
                <>
                  <p
                    data-testid="create-phase"
                    className="mb-2 text-sm font-medium text-amber-600 dark:text-amber-400"
                  >
                    {i18n.t("mobile.create.pendingReview")}
                  </p>
                  <p
                    data-testid="create-detail"
                    className="rounded-[var(--rr)] bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-400"
                  >
                    {i18n.t("mobile.create.taskStale")}
                  </p>
                </>
              ) : phase === "failed" && outcomeUncertain ? (
                // C-7：可能已写/已起窗但结果未证实的失败——主文案中性「待核对」，
                // 保留最后已证阶段（进度条不重画成「全未开始」），不承诺自动打开、
                // 不挂普通重试（页脚只有返回看板/关闭）。
                <>
                  <p
                    data-testid="create-phase"
                    className="mb-2 text-sm font-medium text-amber-600 dark:text-amber-400"
                  >
                    {i18n.t("mobile.create.pendingReview")}
                  </p>
                  {lastPhase !== null && <PhaseSteps phase={lastPhase} />}
                  <p
                    data-testid="create-detail"
                    className="rounded-[var(--rr)] bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-400"
                  >
                    {detail ?? i18n.t("mobile.create.pendingReviewFallback")}
                  </p>
                  <p className="mt-2 text-xs text-[var(--mut)]">
                    {i18n.t("mobile.create.pendingReviewHint")}
                  </p>
                </>
              ) : phase === "failed" ? (
                // 「确定零写」的失败：后端 detail 即分阶段中文现场（api.rs
                // fail_create_task 逐码产出中文，终端窗口保留时附「保留供查看现场」
                // 减压指引）——展示原文，不二次转译；只有这一档允许普通重试。
                <>
                  <p
                    data-testid="create-phase"
                    className="mb-2 text-sm font-medium text-red-600 dark:text-red-400"
                  >
                    {createPhaseLabel("failed")}
                  </p>
                  <p
                    data-testid="create-detail"
                    className="rounded-[var(--rr)] bg-red-500/10 px-3 py-2 text-xs text-red-700 dark:text-red-400"
                  >
                    {detail ?? i18n.t("mobile.create.failedFallback")}
                  </p>
                </>
              ) : phase === "done" ? (
                // 完成：sessionId 在场 → 等看板见**同一身份**的新卡自动跳（导航 effect）；
                // 不在场/超时 → 如实提示去看板查看（页脚提供「返回看板查看」），不伪造跳转
                <>
                  <p
                    data-testid="create-phase"
                    className="mb-2 text-sm font-medium text-green-600 dark:text-green-400"
                  >
                    {createPhaseLabel("done")}
                  </p>
                  <PhaseSteps phase="done" />
                  {detail && (
                    <p
                      data-testid="create-detail"
                      className="mb-3 rounded-[var(--rr)] bg-sky-500/10 px-3 py-2 text-xs text-sky-700 dark:text-sky-400"
                    >
                      {detail}
                    </p>
                  )}
                  {sessionId === null ? (
                    <p className="text-sm text-[var(--mut)]">
                      {i18n.t("mobile.create.createdGoBoard")}
                    </p>
                  ) : doneUnproven ? (
                    // C-8：后端已按「缺归属」降级；旧后端/坏回执仍可能回 done——
                    // 前端不得据此自动导航，只给手动核对出口。
                    <p
                      data-testid="create-unproven-done-hint"
                      className="text-sm text-amber-600 dark:text-amber-400"
                    >
                      {i18n.t("mobile.create.pendingReviewHint")}
                    </p>
                  ) : uncertainDone ? (
                    // C05：done 但回执自报 uncertain（结果待核对）→ 不承诺自动打开，
                    // 如实说明需手动到看板核对
                    <p
                      data-testid="create-uncertain-done-hint"
                      className="text-sm text-amber-600 dark:text-amber-400"
                    >
                      {i18n.t("mobile.create.uncertainDoneHint")}
                    </p>
                  ) : dismissedWhileTracking ? (
                    // C05：跟踪期间主动关闭过面板 → 重开只按原请求查看结果，不承诺
                    // 自动打开（迟到的 done 不再抢导航），如实指向看板手动进入
                    <p data-testid="create-dismissed-hint" className="text-sm text-[var(--mut)]">
                      {i18n.t("mobile.create.createdGoBoard")}
                    </p>
                  ) : waitHint ? (
                    <p
                      data-testid="create-wait-hint"
                      className="text-sm text-amber-600 dark:text-amber-400"
                    >
                      {i18n.t("mobile.create.waitHint")}
                    </p>
                  ) : (
                    <p className="text-sm text-[var(--mut)]">
                      {i18n.t("mobile.create.waitingAutoOpen")}
                    </p>
                  )}
                </>
              ) : (
                // 进行中：四相进度条（只按真实回执点亮）+ detail + 如实说明停止跟踪语义
                <>
                  {receiptYellow && <ActiveHint />}
                  <p data-testid="create-phase" className="mb-3 text-sm font-medium">
                    {phase === null
                      ? i18n.t("mobile.create.phaseFetchingProgress")
                      : createPhaseLabel(phase)}
                  </p>
                  <PhaseSteps phase={phase} />
                  {detail && (
                    <p data-testid="create-detail" className="mb-3 text-xs text-[var(--mut)]">
                      {detail}
                    </p>
                  )}
                  {stalledHint && (
                    <p
                      data-testid="create-stalled-hint"
                      className="mb-3 rounded-[var(--rr)] bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-400"
                    >
                      {i18n.t("mobile.create.stalledHint")}
                    </p>
                  )}
                  <p className="text-xs text-[var(--mut)]">
                    {i18n.t("mobile.create.cancelFootnote")}
                  </p>
                </>
              )}
            </div>
            <footer
              data-testid="create-footer"
              className="flex-none border-t border-[var(--cb)] px-4 py-3"
            >
              {footer}
            </footer>
          </>
        )}
      </section>
    </div>
  );
}

type RequestVerifyPhase = "idle" | "unknown" | "not_started" | "confirmed";

interface RequestVerifyState {
  directory: string;
  requestId: string;
  phase: RequestVerifyPhase;
  sessionId: string | null;
  windowIdentity: string | null;
}

/** status 快照是否明确归属本次请求：requestId 必须原样回显且相等（新客户端），
 *  tool 一旦出现也必须同工具——挡「另一工具复用同 taskId」误认 A。
 *  缺席回显 = 不可信，调用方转原 ID 的持久 GET，绝不清 pending。 */
function statusBoundToRequest(
  snapshot: { requestId?: string; tool?: string },
  boundId: string,
  tool: string
): boolean {
  return snapshot.requestId === boundId && (snapshot.tool === undefined || snapshot.tool === tool);
}

/** POST /session-create 409 的 reasonCode → 分诊文案的 i18n 键（H14 O1 修复：
 *  此前所有 409 一律折叠为「创建任务进行中」——策略门拒绝 OC_LEGACY_DISABLED
 *  的明确原因未直达用户，误导性进行时态。与 400 码表同构分诊；码不在表内
 *  （含裸单飞 {"error":"conflict"}）→ 调用侧按既有单飞文案兜底不变） */
const CREATE_CONFLICT_LABEL_KEYS: Record<string, string> = {
  OC_LEGACY_DISABLED: "mobile.create.conflictLegacyDisabled",
  opencode_window_delivery_unknown: "mobile.create.openCodeWindowUnknown",
  // 意图冲突（同 ID 异意图）单独文案：可查原请求，但绝不改意图伪新建。
  opencode_window_request_conflict: "mobile.create.windowIntentConflict",
};

/** 409 中「结果未知 / 意图冲突」两码可查原请求（只读核对）——据此挂核对入口。
 *  其余 409（策略门 OC_LEGACY_DISABLED、裸单飞占用）无可核对请求，不挂。 */
const REQUEST_VERIFIABLE_CONFLICT_CODES = new Set([
  "opencode_window_delivery_unknown",
  "opencode_window_request_conflict",
]);

/** 409 reasonCode → 分诊文案（提交期现取）：码不在表内 → null（单飞兜底） */
function createConflictLabel(reasonCode: string | undefined): string | null {
  if (reasonCode === undefined) return null;
  const key = CREATE_CONFLICT_LABEL_KEYS[reasonCode];
  return key !== undefined ? i18n.t(key) : null;
}
/** 精确窗匹配（恰好一张）：只认 OpenCode + 同 SID + 同 windowIdentity 的看板卡；
 *  0 张（未上板/身份未定）或多张（身份不可判定）都返回 null——绝不选同名兄弟窗。
 *  手动核对导航与 done 自动上板导航共用本判据，导航与提示语义各自保留。 */
function findExactOpenCodeSession(
  sessions: Session[],
  sessionId: string,
  windowIdentity: string
): Session | null {
  const matches = sessions.filter(
    (s) => s.agentType === "opencode" && s.id === sessionId && s.windowIdentity === windowIdentity
  );
  return matches.length === 1 ? matches[0] : null;
}

const OPENCODE_CREATE_REQUEST_STORAGE = "tuvis.opencode.createRequest";

// 旧链起窗创建的待核对请求：按**目录**持久记账（此前是单条 sessionStorage 记录，
// A 目录提交后改选 B 再提交会把 A 的请求 id 覆盖掉——回到 A 只能新造 id，可能
// 再拉第二个窗）。localStorage 映射 directory → requestId：同一目录的未知结果
// 重提复用同一 id（服务端按 requestId 去重，不自动重发）；仅当该目录任务以
// done + 真实 SID 收口才删除该目录一条。
const OPENCODE_TERMINAL_PENDING_STORAGE = "tuvis.opencode.terminalCreatePending";
const OPENCODE_TERMINAL_PENDING_LEGACY_KEY = "opencode-terminal-create-pending";
const OPENCODE_REQUEST_ID_PATTERN = /^[a-f0-9]{32}$/;

function readOpenCodePendingMap(): Record<string, string> | null {
  let raw: string | null;
  try {
    raw = globalThis.localStorage.getItem(OPENCODE_TERMINAL_PENDING_STORAGE);
  } catch {
    return null;
  }
  try {
    if (raw === null) return {};
    const parsed: unknown = JSON.parse(raw);
    if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) return null;
    const map: Record<string, string> = {};
    for (const [directory, id] of Object.entries(parsed as Record<string, unknown>)) {
      if (typeof id !== "string" || !OPENCODE_REQUEST_ID_PATTERN.test(id)) return null;
      map[directory] = id;
    }
    return map;
  } catch {
    // 无法解析记录不能当作没有待核对请求。
    return null;
  }
}

/** 写入按目录映射；提交前必须确认落盘，否则不能发 POST。 */
function writeOpenCodePendingMap(map: Record<string, string>): boolean {
  const serialized = JSON.stringify(map);
  try {
    globalThis.localStorage.setItem(OPENCODE_TERMINAL_PENDING_STORAGE, serialized);
    return globalThis.localStorage.getItem(OPENCODE_TERMINAL_PENDING_STORAGE) === serialized;
  } catch {
    return false;
  }
}

/** Windows 移动端可判等的写法。仍保留原路径作存储键和提交值。 */
function pendingDirectoryKey(directory: string): string {
  const path = directory.trim().replace(/\\/g, "/");
  if (!/^[a-z]:/i.test(path) || path[2] !== "/") return directory;
  return path.replace(/[/]+$/, "").toLowerCase();
}

function pendingDirectoryMatches(a: string, b: string): boolean {
  return pendingDirectoryKey(a) === pendingDirectoryKey(b);
}

function legacyOpenCodePendingId(directory: string): string | null {
  const raw = globalThis.sessionStorage.getItem(OPENCODE_TERMINAL_PENDING_LEGACY_KEY);
  if (raw === null) return null;
  const legacy = JSON.parse(raw) as { directory?: unknown; id?: unknown } | null;
  if (
    typeof legacy?.directory !== "string" ||
    typeof legacy.id !== "string" ||
    !OPENCODE_REQUEST_ID_PATTERN.test(legacy.id)
  ) {
    throw new Error("Invalid legacy OpenCode creation record");
  }
  return pendingDirectoryMatches(legacy.directory, directory) ? legacy.id : null;
}

/** 读取该目录的待核对请求 ID，兼容旧 sessionStorage 单条记录。 */
function readOpenCodePendingId(directory: string): string | null {
  const map = readOpenCodePendingMap();
  if (map !== null && typeof map[directory] === "string") return map[directory];
  if (map !== null) {
    const storedDirectory = Object.keys(map).find((key) => pendingDirectoryMatches(key, directory));
    if (storedDirectory !== undefined) return map[storedDirectory];
  }
  try {
    const id = legacyOpenCodePendingId(directory);
    if (id !== null && map !== null && writeOpenCodePendingMap({ ...map, [directory]: id })) {
      // 确认迁移落盘后才移除旧记录。清理失败也保留原 ID 用于核对。
      try {
        globalThis.sessionStorage.removeItem(OPENCODE_TERMINAL_PENDING_LEGACY_KEY);
      } catch {
        // 当前映射和旧记录均可继续用于核对。
      }
    }
    return id;
  } catch {
    return null;
  }
}

function rememberOpenCodePendingId(directory: string, id: string): boolean {
  const map = readOpenCodePendingMap();
  if (
    map === null ||
    Object.entries(map).some(
      ([key, value]) => pendingDirectoryMatches(key, directory) && value !== id
    )
  ) {
    return false;
  }
  try {
    const legacyId = legacyOpenCodePendingId(directory);
    if (legacyId !== null && legacyId !== id) return false;
    return writeOpenCodePendingMap({ ...map, [directory]: id });
  } catch {
    return false;
  }
}

/** 只移除本目录匹配的记录，包括未完成迁移的旧记录。读写失败不能当作已清。 */
function forgetOpenCodePendingId(directory: string, id: string): boolean {
  const map = readOpenCodePendingMap();
  if (map === null) return false;
  try {
    if (legacyOpenCodePendingId(directory) === id) {
      globalThis.sessionStorage.removeItem(OPENCODE_TERMINAL_PENDING_LEGACY_KEY);
      if (legacyOpenCodePendingId(directory) === id) return false;
    }
  } catch {
    return false;
  }
  const matches = Object.keys(map).filter(
    (key) => map[key] === id && pendingDirectoryMatches(key, directory)
  );
  if (matches.length === 0) return true;
  for (const key of matches) delete map[key];
  return writeOpenCodePendingMap(map);
}

// 非空异常值也占用本机记录。原值仅用于比对清理，永不展示或作为请求 ID。
function nativeCreateAnchor(value: string | null) {
  return value ? { stored: value, requestId: /^[a-f0-9]{32}$/.test(value) ? value : null } : null;
}

function readStoredOpenCodeRequest() {
  try {
    return nativeCreateAnchor(globalThis.localStorage.getItem(OPENCODE_CREATE_REQUEST_STORAGE));
  } catch {
    return null;
  }
}

// 原生回执和 Windows 持久核对沿用相同核对页，只有用户明确提交才创建。
function OpenCodeCreateFlow({
  visible,
  reviewing,
  onLockedChange,
  onNativeRecoveryChange,
  effectivePath,
  firstMessage,
  hostId,
  boardSessions,
  onOpenSession,
  onClose,
  onBack,
  disabled,
  onActivityChange,
  clearDraft,
  reviewHostName,
  outgoingFirstMessage,
  formYellow,
}: {
  visible: boolean;
  reviewing: boolean;
  onLockedChange: (locked: boolean) => void;
  onNativeRecoveryChange: (active: boolean) => void;
  effectivePath: string;
  firstMessage: string;
  hostId: string;
  boardSessions: Session[];
  onOpenSession?: (s: Session) => void;
  onClose: () => void;
  onBack: () => void;
  disabled: boolean;
  onActivityChange?: (v: boolean) => void;
  clearDraft: () => void;
  reviewHostName: string;
  outgoingFirstMessage: string;
  formYellow: boolean;
}) {
  const tool = "opencode";
  const [epoch] = useState(currentPairingEpoch);
  const [submitting, setSubmitting] = useState(false);
  const [nativeAnchor, setNativeAnchor] = useState(readStoredOpenCodeRequest);
  const nativeRequestId = nativeAnchor?.requestId;
  const initialRequestId = useRef(nativeRequestId);
  const [nativeReceipt, setNativeReceipt] = useState<OpenCodeCreateReceipt | null>(null);
  const [nativeMissing, setNativeMissing] = useState(false);
  const [confirmEndCheck, setConfirmEndCheck] = useState(false);
  const [nativePreview, setNativePreview] = useState<OpenCodeCreatePreview | null>(null);
  const nativeWriteInFlight = useRef(false);
  const windowRequest = useRef<{ directory: string; id: string } | null>(null);
  // 本轮跟踪任务对应的待核对记录（done + 真实 SID 时只清这一条目录记录）
  const taskPendingRequest = useRef<{ directory: string; id: string } | null>(null);
  const policyRequest = useRef<AbortController | null>(null);
  useEffect(
    () => () => {
      policyRequest.current?.abort();
      policyRequest.current = null;
    },
    []
  );
  const [formError, setFormError] = useState<string | null>(null);
  // 中性提示（取消跟踪等），与红色错误分列——用户须能区分「出错」与「如实告知」
  const [notice, setNotice] = useState<string | null>(null);
  // 图2 单次状态核对（见 RequestVerifyState）：丢回执/结果未知/恢复页面时挂起
  const [requestVerify, setRequestVerify] = useState<RequestVerifyState | null>(null);
  const [verifyWaitHint, setVerifyWaitHint] = useState(false);
  const verifyInFlight = useRef<AbortController | null>(null);
  const lastCheck = useRef<{ gen: number; id: string } | null>(null);
  const [checkingRequestId, setCheckingRequestId] = useState<string | null>(null);
  // 异步操作代次：no_task 后的 GET / 持久核对返回时，若用户已取消/切目录/开始 B，
  // 旧结果不得 backToForm 清掉新任务（issue 4）。
  const operationGen = useRef(0);
  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      verifyInFlight.current?.abort();
      verifyInFlight.current = null;
    };
  }, []);
  // ---- 进度态（taskId 非 null 即进度视图；终态/取消/失效回表单 = 置 null） ----
  const [taskId, setTaskId] = useState<number | null>(null);
  const [receiptYellow, setReceiptYellow] = useState(false); // 回执 hasActiveSession 黄字
  const [phase, setPhase] = useState<string | null>(null);
  const [detail, setDetail] = useState<string | null>(null);
  const [sessionId, setSessionId] = useState<string | null>(null);
  // 起窗型终态不可核对（旧服务端 phase=done 但无真实 SID）：不是成功，必须给出
  // 可解释失败与返回重试，不能停在无限等待，也不能导航到不存在的会话。
  const [windowUnverified, setWindowUnverified] = useState(false);
  const [noTask, setNoTask] = useState(false);
  // 设备失效（评审修复④）：进度轮询/提交遇 403 = 设备 cookie 已判废——停拍并
  // 如实告知重新配对（此前只依赖 Board 通道判废，面板内无反馈）
  const [deviceInvalid, setDeviceInvalid] = useState(false);
  const [waitHint, setWaitHint] = useState(false);
  // 停滞提示（评审 P1-8）：跟踪满 CREATE_STALLED_HINT_MS 仍无终态时亮起——
  // 后端 90s 预算无前端镜像，主机进程死亡场景收不到 failed，靠此提示说破
  const [stalledHint, setStalledHint] = useState(false);
  // 本轮任务的跟踪起点（Date.now，提交成功时记）——停滞判定基准
  const startedAtRef = useRef<number | null>(null);
  // 跳转一次性闩：防 boardSessions 每拍更新期间重复触发 onOpenSession
  const navigatedRef = useRef(false);
  const [dismissedWhileTracking, setDismissedWhileTracking] = useState(false);
  useEffect(() => {
    if (!visible && (submitting || taskId !== null)) setDismissedWhileTracking(true);
  }, [visible, submitting, taskId]);
  // 图2 done 导航的权威绑定：只有持久 GET（或后端回显）的 SID + 精确 windowIdentity
  // 才允许匹配看板卡；缺一时不得用裸 SID 选兄弟窗（issue 3）。
  const [doneBinding, setDoneBinding] = useState<{
    sessionId: string;
    windowIdentity: string;
  } | null>(null);
  const boundOpenCodeRequest = useRef<string | null>(null);
  /** 用户结案或收到可信终态时，仅释放该请求的本机记录，不触发投递。 */
  const releasePending = useCallback((directory: string, id: string) => {
    if (!forgetOpenCodePendingId(directory, id)) return false;
    // 目录判等必须与存储同一口径（Windows 大小写/斜杠/尾分隔符别名）：
    // 否则从别名拼法结案后，按原拼法残留的 windowRequest 会在下次提交时
    // 复活已释放的旧 ID（见 handleSubmit 的按目录复用）。
    if (
      windowRequest.current !== null &&
      windowRequest.current.id === id &&
      pendingDirectoryMatches(windowRequest.current.directory, directory)
    ) {
      windowRequest.current = null;
    }
    if (
      taskPendingRequest.current !== null &&
      taskPendingRequest.current.id === id &&
      pendingDirectoryMatches(taskPendingRequest.current.directory, directory)
    ) {
      taskPendingRequest.current = null;
    }
    return true;
  }, []);
  const clearNativeRequest = useCallback((expected: string) => {
    try {
      const stored = globalThis.localStorage.getItem(OPENCODE_CREATE_REQUEST_STORAGE);
      if (stored !== null && stored !== expected) throw new Error("request changed");
      globalThis.localStorage.removeItem(OPENCODE_CREATE_REQUEST_STORAGE);
      if (globalThis.localStorage.getItem(OPENCODE_CREATE_REQUEST_STORAGE) !== null)
        throw new Error("request retained");
    } catch {
      setFormError(i18n.t("mobile.create.pendingClearFailed"));
      return false;
    }
    operationGen.current += 1;
    setConfirmEndCheck(false);
    setNativeAnchor(null);
    setNativeReceipt(null);
    setNativePreview(null);
    setNativeMissing(false);
    setFormError(null);
    return true;
  }, []);

  useEffect(() => {
    const requestId = initialRequestId.current;
    if (!requestId) return;
    let current = true;
    const gen = operationGen.current;
    readOpenCodeCreateReceipt(requestId)
      .then((receipt) => {
        if (
          !current ||
          nativeWriteInFlight.current ||
          gen !== operationGen.current ||
          readStoredOpenCodeRequest()?.requestId !== requestId ||
          !isPairingEpochCurrent(epoch)
        )
          return;
        setNativeReceipt(receipt);
        setNativeMissing(receipt === null);
      })
      .catch(() => {
        if (current && gen === operationGen.current)
          setFormError(i18n.t("mobile.create.nativeCheckFailed"));
      });
    return () => {
      current = false;
    };
  }, [epoch]);

  const ownsNativeRequest = (id: string) =>
    isPairingEpochCurrent(epoch) && readStoredOpenCodeRequest()?.requestId === id;

  const checkNativeRequest = async (
    recover: boolean,
    candidateToken?: string,
    verifyOnly = false
  ) => {
    if (!nativeRequestId || nativeWriteInFlight.current || !ownsNativeRequest(nativeRequestId))
      return;
    const gen = ++operationGen.current;
    setConfirmEndCheck(false);
    nativeWriteInFlight.current = true;
    setSubmitting(true);
    setFormError(null);
    try {
      const receipt = recover
        ? await recoverOpenCodeCreatedSession(nativeRequestId, candidateToken, verifyOnly)
        : await readOpenCodeCreateReceipt(nativeRequestId);
      if (gen !== operationGen.current || !ownsNativeRequest(nativeRequestId)) return;
      setNativeReceipt(receipt);
      setNativeMissing(receipt === null);
    } catch (error) {
      if (gen !== operationGen.current || !ownsNativeRequest(nativeRequestId)) return;
      setFormError(
        i18n.t(
          error instanceof ApiError && error.status === 403
            ? "mobile.create.deviceInvalid"
            : "mobile.create.nativeCheckFailed"
        )
      );
    } finally {
      nativeWriteInFlight.current = false;
      setSubmitting(false);
    }
  };

  const previewNativeRecovery = async () => {
    if (!nativeRequestId || nativeWriteInFlight.current || !ownsNativeRequest(nativeRequestId))
      return;
    const gen = ++operationGen.current;
    setConfirmEndCheck(false);
    nativeWriteInFlight.current = true;
    setSubmitting(true);
    setFormError(null);
    try {
      const preview = await previewOpenCodeCreateRecovery(nativeRequestId);
      if (gen !== operationGen.current || !ownsNativeRequest(nativeRequestId)) return;
      setNativePreview(preview);
    } catch {
      if (gen !== operationGen.current || !ownsNativeRequest(nativeRequestId)) return;
      setFormError(i18n.t("mobile.create.nativeCheckFailed"));
    } finally {
      nativeWriteInFlight.current = false;
      setSubmitting(false);
    }
  };

  const handleSubmit = useCallback(async () => {
    if (
      !reviewing ||
      disabled ||
      !isPairingEpochCurrent(epoch) ||
      !effectivePath ||
      nativeWriteInFlight.current ||
      requestVerify ||
      nativeAnchor
    )
      return;
    // 图2 恢复的同目录 pending 必须先核对释放；即使重新配对（设备 cookie 换了）
    // 也绝不按现有存储 ID 再次 POST。
    if (tool === "opencode") {
      const restored = readOpenCodePendingId(effectivePath);
      if (restored !== null) {
        operationGen.current += 1;
        setRequestVerify({
          directory: effectivePath,
          requestId: restored,
          phase: "idle",
          sessionId: null,
          windowIdentity: null,
        });
        setFormError(null);
        return;
      }
    }
    // 首句预检（评审修复⑥）：与后端 MAX_SEND_CHARS 同标尺（10k）——后端超长回裸
    // bad_request（无 reasonCode），预检给可读提示且免一次必然失败的往返
    if (firstMessage.trim().length > 10000) {
      setFormError(i18n.t("mobile.create.firstMessageTooLong"));
      return;
    }
    operationGen.current += 1;
    const gen = operationGen.current;
    setDismissedWhileTracking(false);
    setSubmitting(true);
    setFormError(null);
    setNotice(null);
    // 新一轮提交重置上轮核对态与「本轮待核对记录」引用；存储里的按目录记录不受影响。
    setRequestVerify(null);
    setVerifyWaitHint(false);
    setDoneBinding(null);
    boundOpenCodeRequest.current = null;
    taskPendingRequest.current = null;
    // 提到 try 外：catch 需凭它判断本次 POST 是否已带原请求 ID（丢回执时据此核对）。
    let windowRequestId: string | undefined;
    try {
      if (tool === "opencode") {
        // 在发出任一创建 POST 前确定路径；原生失败后不得改走旧创建。
        nativeWriteInFlight.current = true;
        const preflight = new AbortController();
        policyRequest.current = preflight;
        const timer = setTimeout(() => preflight.abort(), 5_000);
        const routing = await fetchOpenCodePolicy(preflight.signal).finally(() =>
          clearTimeout(timer)
        );
        if (
          !isPairingEpochCurrent(epoch) ||
          policyRequest.current !== preflight ||
          gen !== operationGen.current
        )
          return;
        policyRequest.current = null;
        if (preflight.signal.aborted) {
          setFormError(i18n.t("mobile.create.createRequestFailed"));
          return;
        }
        const useNative =
          routing?.platform === "macos" &&
          routing.policy === "native_only" &&
          routing.createRoute === "opencode_native";
        const useLegacy = routing?.platform === "windows" && routing.createRoute === "legacy";
        if (!useNative && !useLegacy) {
          setFormError(i18n.t("mobile.create.conflictLegacyDisabled"));
          return;
        }
        if (useNative) {
          const stored = nativeCreateAnchor(
            globalThis.localStorage.getItem(OPENCODE_CREATE_REQUEST_STORAGE)
          );
          if (stored) {
            setNativeAnchor(stored);
            setNativeReceipt(null);
            return;
          }
          const requestId = newOpenCodeCreateRequestId();
          globalThis.localStorage.setItem(OPENCODE_CREATE_REQUEST_STORAGE, requestId);
          setNativeAnchor(nativeCreateAnchor(requestId));
          setNativeMissing(false);
          const receipt = await createOpenCodeNativeSession(
            requestId,
            effectivePath,
            firstMessage.trim()
          );
          if (
            gen !== operationGen.current ||
            readStoredOpenCodeRequest()?.requestId !== requestId ||
            !isPairingEpochCurrent(epoch)
          )
            return;
          setNativeReceipt(receipt);
          return;
        }
        // 异步 policy 之后、真正 POST 之前再硬挡一次：policy 在途期间本机可能已
        // 写下待核对 ID（本会话或页面恢复）。任意已存未释放 ID 只能 GET 核对，
        // 绝不再次 POST；只有首次新创建（此刻尚无 ID）能通过到这里。
        const storedPending = readOpenCodePendingId(effectivePath);
        if (storedPending !== null) {
          windowRequest.current = null;
          taskPendingRequest.current = null;
          setRequestVerify({
            directory: effectivePath,
            requestId: storedPending,
            phase: "idle",
            sessionId: null,
            windowIdentity: null,
          });
          setFormError(null);
          return;
        }
        // 按目录取回待核对请求 id（无已存 ID 时才是本次首次新创建，生成新 ID 后
        // 才持久并 POST；有已存 ID 的分支在上面已硬挡）。判等与存储同口径：
        // Windows 别名拼写视为同一目录，避免已释放的旧 ID 按原拼法复活复用。
        if (
          windowRequest.current === null ||
          !pendingDirectoryMatches(windowRequest.current.directory, effectivePath)
        ) {
          // 上方已确认该目录无未释放 ID：这里必是首次新创建，生成新 ID。
          windowRequest.current = {
            directory: effectivePath,
            id: newOpenCodeCreateRequestId(),
          };
        }
        // 存储不可用（隐私模式/配额满）时**绝不在未持久的情况下发 POST**：否则
        // 本次起的窗在重开后无法凭 requestId 核对，用户再点一次就会起第二个窗。
        // 如实报错、零 POST、保持表单态（用户可在放宽浏览器存储后重试）。
        if (!rememberOpenCodePendingId(windowRequest.current.directory, windowRequest.current.id)) {
          windowRequest.current = null;
          setFormError(i18n.t("mobile.create.createRequestFailed"));
          return;
        }
        windowRequestId = windowRequest.current.id;
        taskPendingRequest.current = windowRequest.current;
        boundOpenCodeRequest.current = windowRequest.current.id;
      }
      const r = await createSession({
        expectedHostId: hostId,
        tool,
        projectPath: effectivePath,
        ...(windowRequestId ? { requestId: windowRequestId } : {}),
        // 首句留空 → 省键（JSON.stringify 跳过 undefined），后端缺省探针 hi
        ...(firstMessage.trim() ? { firstMessage: firstMessage.trim() } : {}),
      });
      if (!mountedRef.current || gen !== operationGen.current) return;
      if ("kind" in r) {
        // 400/409 是类型化返回值（业务流，非异常）——分診文案后留在表单可改可重试
        if (r.kind === "host_changed") {
          setFormError(i18n.t("mobile.workspace.hostIdentityPending"));
          return;
        }
        if (r.kind === "conflict") {
          // H14 O1：按 reasonCode 分诊（码表映射的明确文案，如策略门禁旧链的
          // 原因 + 指向桌面端）——码表外（裸单飞占用）回落既有「进行中」文案；
          // 服务端 reason 原串含机器前缀，不直接上屏（H05 纪律）
          setFormError(
            createConflictLabel(r.reasonCode) ?? i18n.t("mobile.create.conflictTaskActive")
          );
          // 结果未知 / 意图冲突：本机仍持原 ID，可只读核对原请求；绝不因冲突
          // 改意图、换新 ID 伪新建（服务端按同 ID 异意图已拒绝）。
          if (
            tool === "opencode" &&
            windowRequestId !== undefined &&
            r.reasonCode !== undefined &&
            REQUEST_VERIFIABLE_CONFLICT_CODES.has(r.reasonCode)
          ) {
            setRequestVerify({
              directory: effectivePath,
              requestId: windowRequestId,
              phase: "idle",
              sessionId: null,
              windowIdentity: null,
            });
          }
        } else {
          if (windowRequestId !== undefined) {
            if (
              r.retryableBeforeLaunch !== true ||
              !releasePending(effectivePath, windowRequestId)
            ) {
              setRequestVerify({
                directory: effectivePath,
                requestId: windowRequestId,
                phase: r.retryableBeforeLaunch === true ? "not_started" : "idle",
                sessionId: null,
                windowIdentity: null,
              });
            }
          }
          // 后端 reason（定位详情，如黑名单命中段+所属表）优先于本地码表——
          // 修复批 I1：定位信息直达用户，缺省再按码表/兜底（评审建议形态）
          setFormError(
            r.reasonCode
              ? createFailureLabel(r.reasonCode, r.reason)
              : i18n.t("mobile.create.rejectGeneric")
          );
        }
        return;
      }
      // 200：进入进度态（重置上一轮终态残留）
      setReceiptYellow(r.hasActiveSession);
      setPhase(null);
      setDetail(null);
      setSessionId(null);
      setNoTask(false);
      setWaitHint(false);
      setStalledHint(false);
      setDeviceInvalid(false);
      setWindowUnverified(false);
      navigatedRef.current = false;
      startedAtRef.current = Date.now();
      setTaskId(r.taskId);
    } catch (e) {
      if (!mountedRef.current || gen !== operationGen.current) return;
      if (
        tool === "opencode" &&
        e instanceof ApiError &&
        (e.status === 400 || e.status === 409) &&
        !e.data?.requestId
      ) {
        // 缺原请求号的错误不能证明未发，保留本机核对入口。
        if (typeof e.data?.reasonCode === "string") {
          setFormError(
            e.data.reasonCode === "OC_STORE_FAILED"
              ? i18n.t("mobile.create.nativeCheckFailed")
              : String(e.data.reason ?? i18n.t("mobile.create.createRequestFailed"))
          );
          return;
        }
      }
      if (e instanceof ApiError && e.status === 403) {
        // 评审修复④：设备失效在本面板可辨（cookie 判废）——如实指向重新配对
        setFormError(i18n.t("mobile.create.deviceInvalid"));
      } else if (
        tool === "opencode" &&
        windowRequestId !== undefined &&
        !(e instanceof ApiError && (e.status === 400 || e.status === 409))
      ) {
        // 图2 POST 丢回执（网络/5xx）：请求可能已被主机受理。按目录保留原 ID，
        // 只提供只读核对入口；绝不自动重发、绝不生成新 ID 冒充新建。
        setRequestVerify({
          directory: effectivePath,
          requestId: windowRequestId,
          phase: "idle",
          sessionId: null,
          windowIdentity: null,
        });
        setFormError(i18n.t("mobile.create.windowReceiptUnknown"));
      } else {
        // ApiError（5xx/网络）：通用文案（Board 会话通道会统一判废 403 会话态）
        setFormError(i18n.t("mobile.create.createRequestFailed"));
      }
    } finally {
      policyRequest.current = null;
      nativeWriteInFlight.current = false;
      setSubmitting(false);
    }
  }, [
    effectivePath,
    firstMessage,
    releasePending,
    reviewing,
    disabled,
    epoch,
    hostId,
    requestVerify,
    nativeAnchor,
  ]);

  /** 终态/失效/取消 → 回表单（已填项保留）；msg 为中性提示（取消跟踪用） */
  const backToForm = useCallback((msg?: string) => {
    // 任何回表单动作都作废旧代次：在途 GET 的迟到结果不得清掉新任务
    operationGen.current += 1;
    // 轮询只认「成功提交当前 task 的绑定记录」：取消/回表单即丢弃，
    // 不得让旧 windowRequest 在切工具后被下一轮轮询带上。
    taskPendingRequest.current = null;
    windowRequest.current = null;
    setDoneBinding(null);
    boundOpenCodeRequest.current = null;
    setTaskId(null);
    setPhase(null);
    setDetail(null);
    setSessionId(null);
    setNoTask(false);
    setWaitHint(false);
    setStalledHint(false);
    setDeviceInvalid(false);
    setWindowUnverified(false);
    setReceiptYellow(false);
    if (msg !== undefined) {
      setFormError(null);
      setNotice(msg);
    }
  }, []);

  /** taskId 跨重启可复用：task status 的 no_task / 请求不识别不能凭空清 pending。
   *  转原 requestId 的持久状态核对——只有主机明确证明的 not_started/confirmed 才
   *  给对应出口，unknown 保留原 ID 待核对，绝不重发 POST。 */
  const fallbackToPersistentStatus = useCallback(
    async (ctx: { directory: string; id: string }, gen: number, isAlive: () => boolean) => {
      // await 返回后必须复核：用户可能已取消/切目录/开始 B（issue 4）
      const settle = (state: RequestVerifyState, error: string | null) => {
        if (!mountedRef.current || !isAlive() || gen !== operationGen.current) return;
        const localCleared = state.phase !== "confirmed" || releasePending(ctx.directory, ctx.id);
        setRequestVerify(state);
        setVerifyWaitHint(false);
        setFormError(localCleared ? error : i18n.t("mobile.create.pendingClearFailed"));
        backToForm();
      };
      try {
        const result = await fetchSessionCreateRequestStatus(ctx.id);
        if (result.status === "confirmed" && result.sessionId && result.windowIdentity) {
          settle(
            {
              directory: ctx.directory,
              requestId: ctx.id,
              phase: "confirmed",
              sessionId: result.sessionId,
              windowIdentity: result.windowIdentity,
            },
            null
          );
        } else if (result.status === "not_started") {
          settle(
            {
              directory: ctx.directory,
              requestId: ctx.id,
              phase: "not_started",
              sessionId: null,
              windowIdentity: null,
            },
            i18n.t("mobile.create.requestStatusNotStarted")
          );
        } else {
          settle(
            {
              directory: ctx.directory,
              requestId: ctx.id,
              phase: "unknown",
              sessionId: null,
              windowIdentity: null,
            },
            i18n.t("mobile.create.requestStatusUnknown")
          );
        }
      } catch {
        // 核对失败（404/网络/错回执）：保留原 ID，回到表单并给出可再核对的入口
        settle(
          {
            directory: ctx.directory,
            requestId: ctx.id,
            phase: "idle",
            sessionId: null,
            windowIdentity: null,
          },
          i18n.t("mobile.create.requestCheckFailed")
        );
      }
    },
    [backToForm, releasePending]
  );

  /** 只读核对：只 GET 原 requestId 的持久状态，绝不 POST、绝不生成新 ID。
   *  in-flight 闩防止连点产生多次 GET；未知态保留按钮可继续核对。 */
  const checkRequestStatus = useCallback(
    async (target: RequestVerifyState) => {
      if (verifyInFlight.current) return;
      const gen = operationGen.current;
      const controller = new AbortController();
      verifyInFlight.current = controller;
      lastCheck.current = { gen, id: target.requestId };
      setCheckingRequestId(target.requestId);
      setFormError(null);
      let timer: ReturnType<typeof setTimeout> | undefined;
      try {
        const result = await Promise.race([
          fetchSessionCreateRequestStatus(target.requestId, controller.signal),
          new Promise<never>((_, reject) => {
            timer = setTimeout(() => {
              controller.abort();
              reject(new Error("OpenCode create status timed out"));
            }, 5000);
          }),
        ]);
        if (!mountedRef.current || gen !== operationGen.current) return;
        if (result.status === "confirmed" && result.sessionId && result.windowIdentity) {
          if (!releasePending(target.directory, target.requestId)) {
            setFormError(i18n.t("mobile.create.pendingClearFailed"));
          }
          setRequestVerify({
            ...target,
            phase: "confirmed",
            sessionId: result.sessionId,
            windowIdentity: result.windowIdentity,
          });
          setVerifyWaitHint(false);
        } else if (result.status === "not_started") {
          setRequestVerify({
            ...target,
            phase: "not_started",
            sessionId: null,
            windowIdentity: null,
          });
          setVerifyWaitHint(false);
          setFormError(i18n.t("mobile.create.requestStatusNotStarted"));
        } else {
          setRequestVerify({ ...target, phase: "unknown", sessionId: null, windowIdentity: null });
          setVerifyWaitHint(false);
          setFormError(i18n.t("mobile.create.requestStatusUnknown"));
        }
      } catch {
        if (mountedRef.current && gen === operationGen.current) {
          setRequestVerify({ ...target, phase: "unknown", sessionId: null, windowIdentity: null });
          setVerifyWaitHint(false);
          setFormError(i18n.t("mobile.create.requestStatusUnknown"));
        }
      } finally {
        if (timer !== undefined) clearTimeout(timer);
        if (verifyInFlight.current === controller) {
          verifyInFlight.current = null;
          setCheckingRequestId(null);
        }
      }
    },
    [releasePending]
  );

  // 进入已有记录的目录时只读核对一次。短延时避免输入路径时逐字发请求。
  useEffect(() => {
    if (tool !== "opencode" || !effectivePath || taskId !== null || nativeAnchor !== null) return;
    const id = readOpenCodePendingId(effectivePath);
    if (!id) return;
    const gen = operationGen.current;
    const target: RequestVerifyState = {
      directory: effectivePath,
      requestId: id,
      phase: "idle",
      sessionId: null,
      windowIdentity: null,
    };
    setRequestVerify((prev) => (prev?.requestId === id ? prev : target));
    const timer = setTimeout(() => {
      if (gen !== operationGen.current || readOpenCodePendingId(effectivePath) !== id) return;
      if (lastCheck.current?.gen === gen && lastCheck.current.id === id) return;
      void checkRequestStatus(target);
    }, 350);
    return () => clearTimeout(timer);
  }, [tool, effectivePath, taskId, nativeAnchor, checkRequestStatus]);

  /** 结束本机跟踪不重发。unknown 仍是未知，另建只能由后续表单提交发起。 */
  const finishRequestCheck = useCallback(() => {
    if (!requestVerify || requestVerify.phase === "idle" || verifyInFlight.current) return;
    if (!releasePending(requestVerify.directory, requestVerify.requestId)) {
      setFormError(i18n.t("mobile.create.pendingClearFailed"));
      return;
    }
    operationGen.current += 1;
    setRequestVerify(null);
    setVerifyWaitHint(false);
    setDoneBinding(null);
    boundOpenCodeRequest.current = null;
    setFormError(null);
    if (requestVerify.phase === "unknown") {
      clearDraft();
      setNotice(i18n.t("mobile.create.stoppedCheckingUnknown"));
    } else {
      setNotice(null);
    }
  }, [requestVerify, releasePending, clearDraft]);

  /** confirmed 查看入口：只按 SID + 精确 windowIdentity 匹配已有看板卡，
   *  绝不选同 SID 的兄弟窗；找不到时明确等待，不伪造 Session、不导航。 */
  const viewConfirmedSession = useCallback(() => {
    if (
      !requestVerify ||
      requestVerify.phase !== "confirmed" ||
      !requestVerify.sessionId ||
      !requestVerify.windowIdentity
    ) {
      return;
    }
    const hit = findExactOpenCodeSession(
      boardSessions,
      requestVerify.sessionId,
      requestVerify.windowIdentity
    );
    if (hit === null) {
      setVerifyWaitHint(true);
      return;
    }
    onOpenSession?.(hit);
    onClose();
  }, [requestVerify, boardSessions, onOpenSession, onClose]);

  // 进度轮询（2s，挂入即拍）：终态（done/failed）与失效（no_task）即停；
  // 单拍网络异常不终止——任务在主机侧继续跑，兔维斯 重启会以 404 no_task 判定，
  // 不因一次抖动放弃跟踪（fetchSessionMessages「本层无状态」同纪律）
  useEffect(() => {
    if (taskId === null) return;
    let alive = true;
    const gen = operationGen.current;
    let timer: ReturnType<typeof setTimeout> | null = null;
    /** 确认事实与本机清理分开。存储失败时留在可重新结案的表单，不静默跳转。 */
    const settleTaskPending = (
      pending: { directory: string; id: string } | null,
      terminal: Pick<RequestVerifyState, "phase" | "sessionId" | "windowIdentity">
    ) => {
      if (!mountedRef.current || !alive || gen !== operationGen.current) return false;
      if (pending === null || releasePending(pending.directory, pending.id)) return true;
      setRequestVerify({ directory: pending.directory, requestId: pending.id, ...terminal });
      setVerifyWaitHint(false);
      setFormError(i18n.t("mobile.create.pendingClearFailed"));
      backToForm();
      return false;
    };
    const poll = async () => {
      let scheduleNext = true;
      try {
        // taskId 跨重启可复用：OpenCode 带原 ID 轮询时，快照必须明确 echo 同 ID
        // （且 tool 若出现须相同）才认领；缺失/不符一律转原 ID 的持久 GET。
        // 只用本次成功提交该 task 时登记的绑定记录；不回退到上次 OpenCode
        // windowRequest（取消后切别的工具会把旧 ID 带进新一轮轮询）。
        const pendingCtx = taskPendingRequest.current;
        const r = await fetchCreateStatus(taskId, {
          expectedHostId: hostId,
          tool,
          projectPath: effectivePath,
          requestId: pendingCtx?.id,
        });
        if (!alive || gen !== operationGen.current) return;
        if ("kind" in r) {
          scheduleNext = false;
          if (pendingCtx !== null) {
            await fallbackToPersistentStatus(pendingCtx, gen, () => alive);
          } else {
            setNoTask(true);
          }
        } else if (pendingCtx !== null && !statusBoundToRequest(r, pendingCtx.id, "opencode")) {
          // 缺 echo / echo 不等 / 工具不符：不可信，转原 ID 持久核对，不清 pending
          scheduleNext = false;
          await fallbackToPersistentStatus(pendingCtx, gen, () => alive);
        } else {
          setPhase(r.phase);
          setDetail(createProgressDetail(r.phase, r.detail));
          setSessionId(r.sessionId);
          // 旧服务端共享创建在纯起窗路径上以 done 且无真实 SID 收口（windowRequested
          // 只是过程标记）。真实 SID 才是成功：无 SID 的 done 按「不可核对」失败处置，
          // 停止轮询并给出返回重试，不渲染成功文案、不导航。
          if (r.phase === "done" && r.sessionId === null && tool === "opencode") {
            setWindowUnverified(true);
          }
          if (r.phase === "failed" && r.retryableBeforeLaunch === true) {
            // 主机证明没有启动：绑定已由 echo 校验，安全释放该目录记录。
            if (
              !settleTaskPending(pendingCtx, {
                phase: "not_started",
                sessionId: null,
                windowIdentity: null,
              })
            )
              return;
          }
          if (r.phase === "done" && r.sessionId !== null) {
            // 图2 done 导航只认 SID + 精确 windowIdentity：优先用后端回显，
            // 否则按原 ID 持久 GET（backend 正在确认是否可直接附字段）。
            const sid = r.sessionId;
            if (typeof r.windowIdentity === "string" && r.windowIdentity) {
              const binding = { sessionId: sid, windowIdentity: r.windowIdentity };
              if (!settleTaskPending(pendingCtx, { phase: "confirmed", ...binding })) return;
              setDoneBinding(binding);
            } else if (pendingCtx !== null) {
              void fetchSessionCreateRequestStatus(pendingCtx.id)
                .then((status) => {
                  if (
                    !mountedRef.current ||
                    !alive ||
                    gen !== operationGen.current ||
                    status.status !== "confirmed" ||
                    !status.sessionId ||
                    !status.windowIdentity ||
                    status.sessionId !== sid
                  ) {
                    return;
                  }
                  const binding = {
                    sessionId: status.sessionId,
                    windowIdentity: status.windowIdentity,
                  };
                  if (!settleTaskPending(pendingCtx, { phase: "confirmed", ...binding })) return;
                  setDoneBinding(binding);
                })
                .catch(() => {
                  /* 持久核对失败：无精确身份，导航 effect 保持等待，不选裸 SID */
                });
            }
          }
          if (r.phase === "done" || r.phase === "failed") scheduleNext = false;
        }
      } catch (e) {
        // 迟到的 403 必须复核代次：用户可能已取消/开始 B，旧轮询的失效态
        // 不得覆盖新任务（与 no_task 后 await GET 同一纪律）。
        if (!alive || gen !== operationGen.current) return;
        if (e instanceof ApiError && e.status === 403) {
          // 评审修复④：设备失效——停拍并置失效态（继续轮询只会 403 空转）
          scheduleNext = false;
          setDeviceInvalid(true);
        }
        /* 其余单拍失败：下一拍再试（不终止轮询） */
      }
      // 停滞判定（评审 P1-8）：仍在拍且已过 120s 无终态 → 亮提示（不停拍——
      // 后端管线 90s 预算 + 裕量；主机进程死亡收不到 failed 的场景靠此说破）
      if (
        alive &&
        scheduleNext &&
        startedAtRef.current !== null &&
        Date.now() - startedAtRef.current > CREATE_STALLED_HINT_MS
      ) {
        setStalledHint(true);
      }
      if (alive && scheduleNext) timer = setTimeout(() => void poll(), CREATE_POLL_MS);
    };
    void poll();
    return () => {
      alive = false;
      if (timer) clearTimeout(timer);
    };
    // tool 只用于「OpenCode 无 SID 的 done 判为不可核对」；进度态下工具不可改，
    // 入依赖仅满足 exhaustive-deps（不会引发额外重启轮询的语义）。
  }, [taskId, effectivePath, hostId, fallbackToPersistentStatus, releasePending, backToForm]);

  // done + sessionId → 看板快照见新卡才跳：以快照里的真实 Session 对象复用既有
  // 导航（onOpenSession = App.setSelected），不新造路由、不伪造字段。快照未到时
  // 等 Board 的 SSE/轮询把 boardSessions 推新（本组件零额外轮询），至多 WAIT_BOARD_MS
  useEffect(() => {
    if (
      !visible ||
      dismissedWhileTracking ||
      phase !== "done" ||
      sessionId === null ||
      navigatedRef.current
    )
      return;
    let hit: Session | undefined;
    if (boundOpenCodeRequest.current !== null) {
      // 图2：Windows OpenCode 只按持久核对的 SID + 精确 windowIdentity 匹配，
      // 缺绑定时保持等待，绝不凭裸 SID 选中同名兄弟窗（issue 3）。
      if (doneBinding === null || doneBinding.sessionId !== sessionId) return;
      const match = findExactOpenCodeSession(
        boardSessions,
        doneBinding.sessionId,
        doneBinding.windowIdentity
      );
      if (match === null) return;
      hit = match;
    } else {
      // 其它工具：保持既有裸 SID 导航语义（零漂移）
      hit = boardSessions.find((s) => s.agentType === tool && s.id === sessionId);
    }
    if (!hit) return;
    navigatedRef.current = true;
    onActivityChange?.(false);
    onOpenSession?.(hit);
    onClose();
  }, [
    visible,
    dismissedWhileTracking,
    phase,
    sessionId,
    doneBinding,
    boardSessions,
    tool,
    onActivityChange,
    onOpenSession,
    onClose,
  ]);

  // done 后的上板等待时限：超时置如实提示（不阻断——上板晚到仍走上方 effect 跳转）
  useEffect(() => {
    if (phase !== "done" || sessionId === null) return;
    setWaitHint(false);
    const t = setTimeout(() => setWaitHint(true), WAIT_BOARD_MS);
    return () => clearTimeout(t);
  }, [phase, sessionId]);

  useEffect(() => {
    onActivityChange?.(submitting || taskId !== null || !!nativeAnchor || !!requestVerify);
  }, [onActivityChange, submitting, taskId, nativeAnchor, requestVerify]);
  useEffect(() => {
    onLockedChange(!!requestVerify);
    onNativeRecoveryChange(!!nativeAnchor);
    // 只在本次核对或提交结果到达时回到填写页。再次进入核对不能被旧错误弹回。
    if (!submitting && taskId === null && !nativeAnchor && (requestVerify || formError)) onBack();
  }, [
    onLockedChange,
    onNativeRecoveryChange,
    submitting,
    taskId,
    nativeAnchor,
    requestVerify,
    formError,
    onBack,
  ]);
  useEffect(() => {
    if (reviewing) {
      setFormError(null);
      setNotice(null);
    }
  }, [reviewing]);
  useEffect(
    () => () => {
      onLockedChange(false);
      onActivityChange?.(false);
    },
    [onLockedChange, onActivityChange]
  );
  if (!reviewing && !nativeAnchor && !requestVerify && !formError && !notice) return null;
  const activeHint = <ActiveHint />;
  const notSent = nativeReceipt?.creation === "not_sent";
  const completed =
    nativeReceipt?.creation === "created" &&
    !!nativeReceipt.sessionId &&
    nativeReceipt.window === "opened" &&
    (nativeReceipt.firstSentenceStatus === null ||
      nativeReceipt.firstSentenceStatus === "confirmed");
  const firstStatus = nativeReceipt?.firstSentenceStatus;
  const firstLabel =
    firstStatus === "confirmed"
      ? "nativeFirstSent"
      : firstStatus === "not_sent" || firstStatus === "not_accepted"
        ? "nativeFirstNotSent"
        : firstStatus === "queued"
          ? "nativeFirstQueued"
          : firstStatus === "acknowledged"
            ? "nativeFirstAccepted"
            : firstStatus === "pending"
              ? "nativeFirstPending"
              : "nativeFirstUnknown";
  const matchingSessions = boardSessions.filter(
    (item) =>
      item.id === nativeReceipt?.sessionId &&
      item.agentType === "opencode" &&
      (nativeReceipt?.windowIdentity
        ? item.windowIdentity === nativeReceipt.windowIdentity
        : !item.windowIdentity)
  );
  const openedSession = matchingSessions.length === 1 ? matchingSessions[0] : null;
  const finishCheck = () => {
    if (!nativeAnchor || nativeWriteInFlight.current || !clearNativeRequest(nativeAnchor.stored))
      return;
    onBack();
  };
  return (
    <div
      className={
        reviewing || nativeAnchor
          ? "min-h-0 flex-1 overflow-y-auto px-4 py-4"
          : "max-h-[40%] overflow-y-auto px-4 pt-3"
      }
    >
      {nativeAnchor ? (
        <section className="space-y-3" data-testid="opencode-create-receipt">
          <p role="status" className="font-medium">
            {i18n.t(
              !nativeRequestId
                ? "mobile.create.nativeInvalidRecord"
                : notSent
                  ? "mobile.create.nativeNotSent"
                  : `mobile.create.nativeWindow.${
                      nativeReceipt?.creation === "unconfirmed" &&
                      nativeReceipt.window === "created"
                        ? "pending"
                        : (nativeReceipt?.window ?? "pending")
                    }`
            )}
          </p>
          {nativeReceipt?.directory && (
            <p className="text-sm break-all">{nativeReceipt.directory}</p>
          )}
          {nativeReceipt?.sessionId && (
            <p className="text-xs break-all text-[var(--mut)]">{nativeReceipt.sessionId}</p>
          )}
          {nativeReceipt?.reason && <p className="text-sm">{nativeReceipt.reason}</p>}
          {!notSent && nativeReceipt && firstStatus !== null && (
            <p className="text-sm">{i18n.t(`mobile.create.${firstLabel}`)}</p>
          )}
          {!notSent && nativeReceipt?.reasonCode && !nativeReceipt.reason && (
            <p className="text-xs break-all">{nativeReceipt.reasonCode}</p>
          )}
          {nativeReceipt?.sessionId &&
            nativeReceipt.window !== "opened" &&
            nativeReceipt.reasonCode === "OC_GENERATION_MISMATCH" &&
            !nativePreview && (
              <button
                type="button"
                disabled={submitting}
                className="block text-sm underline"
                onClick={() => void previewNativeRecovery()}
              >
                {i18n.t("mobile.create.nativePreview")}
              </button>
            )}
          {nativePreview && (
            <div className="space-y-2 rounded-[var(--rr)] border border-[var(--cb)] p-3 text-sm">
              <p>
                {i18n.t("mobile.create.nativePreviewTarget", {
                  serviceId: nativePreview.serviceId,
                  pid: nativePreview.servicePid,
                })}
              </p>
              <p className="break-all">{nativePreview.directory}</p>
              <button
                type="button"
                disabled={submitting}
                className="underline"
                onClick={() => {
                  const token = nativePreview.previewToken;
                  setNativePreview(null);
                  void checkNativeRequest(true, token);
                }}
              >
                {i18n.t("mobile.create.nativeConfirmTarget")}
              </button>
            </div>
          )}
          {nativeMissing && <p className="text-sm">{i18n.t("mobile.create.nativeMissing")}</p>}
          {formError && (
            <p className="text-sm text-red-600" role="alert">
              {formError}
            </p>
          )}
          {nativeRequestId && (
            <button
              type="button"
              disabled={submitting}
              onClick={() =>
                void checkNativeRequest(
                  nativeReceipt?.creation === "unconfirmed" && nativeReceipt.window !== "blocked",
                  undefined,
                  true
                )
              }
              className="rounded-[var(--rr)] border border-[var(--cb)] px-3 py-2 text-sm"
            >
              {i18n.t("mobile.create.nativeCheck")}
            </button>
          )}
          {nativeReceipt?.creation === "created" &&
            nativeReceipt.sessionId &&
            nativeReceipt.window !== "blocked" &&
            nativeReceipt.window !== "opened" && (
              <button
                type="button"
                disabled={submitting}
                onClick={() => void checkNativeRequest(true)}
                className="ml-2 rounded-[var(--rr)] border border-[var(--cb)] px-3 py-2 text-sm"
              >
                {i18n.t("mobile.create.nativeCheckWindow")}
              </button>
            )}
          {openedSession && (
            <button
              type="button"
              className="block text-sm underline"
              onClick={() => {
                onOpenSession?.(openedSession);
                onClose();
              }}
            >
              {i18n.t("mobile.create.nativeViewSession")}
            </button>
          )}
          {completed || notSent ? (
            <button
              type="button"
              disabled={submitting}
              className="block text-sm underline"
              onClick={finishCheck}
            >
              {i18n.t(notSent ? "mobile.create.nativeEdit" : "mobile.create.nativeNew")}
            </button>
          ) : (
            <div className="space-y-2 text-sm">
              <p>{i18n.t("mobile.create.nativeEndHint")}</p>
              {confirmEndCheck ? (
                <div className="flex gap-4">
                  <button
                    type="button"
                    className="underline"
                    disabled={submitting}
                    onClick={finishCheck}
                  >
                    {i18n.t("mobile.create.nativeEndConfirm")}
                  </button>
                  <button
                    type="button"
                    className="underline"
                    disabled={submitting}
                    onClick={() => setConfirmEndCheck(false)}
                  >
                    {i18n.t("mobile.create.nativeKeepChecking")}
                  </button>
                </div>
              ) : (
                <button
                  type="button"
                  className="underline"
                  disabled={submitting}
                  onClick={() => setConfirmEndCheck(true)}
                >
                  {i18n.t("mobile.create.nativeEnd")}
                </button>
              )}
            </div>
          )}
        </section>
      ) : taskId === null ? (
        <>
          {notice && (
            <p
              data-testid="create-notice"
              className="mb-3 rounded-[var(--rr)] bg-sky-500/10 px-3 py-2 text-xs text-sky-700 dark:text-sky-400"
            >
              {notice}
            </p>
          )}
          {formError && (
            <p
              data-testid="create-error"
              className={`mb-3 rounded-[var(--rr)] px-3 py-2 text-xs ${
                requestVerify?.phase === "unknown"
                  ? "bg-[var(--cbg)] text-[var(--mut)]"
                  : "bg-red-500/10 text-red-700 dark:text-red-400"
              }`}
            >
              {formError}
            </p>
          )}

          {/* 图2 单次持久状态核对（Windows OpenCode 旧链丢回执/409 结果未知）：
                只 GET 本机按目录保留的原 requestId，绝不自动 POST / 生成新 ID。
                未知可手动结束跟踪；已确认可查看精确窗口，也可回表单另建。 */}
          {requestVerify && (
            <section
              data-testid="create-request-verify"
              className="mb-4 space-y-2 rounded-[var(--rr)] border border-[var(--cb)] bg-[var(--cbg)] p-3"
            >
              <p className="text-xs break-all text-[var(--mut)]">{requestVerify.requestId}</p>
              {(requestVerify.phase === "idle" || requestVerify.phase === "unknown") && (
                <button
                  type="button"
                  data-testid="create-verify"
                  disabled={submitting || checkingRequestId === requestVerify.requestId}
                  onClick={() => void checkRequestStatus(requestVerify)}
                  className="rounded-[var(--rr)] border border-[var(--cb)] px-3 py-2 text-sm"
                >
                  {i18n.t(
                    checkingRequestId === requestVerify.requestId
                      ? "mobile.create.checkingRequest"
                      : "mobile.create.verifyRequest"
                  )}
                </button>
              )}
              {requestVerify.phase === "unknown" && (
                <button
                  type="button"
                  data-testid="create-stop-checking"
                  disabled={submitting || checkingRequestId === requestVerify.requestId}
                  onClick={finishRequestCheck}
                  className="block text-sm underline"
                >
                  {i18n.t("mobile.create.stopChecking")}
                </button>
              )}
              {(requestVerify.phase === "not_started" || requestVerify.phase === "confirmed") && (
                <button
                  type="button"
                  data-testid="create-new-request"
                  onClick={finishRequestCheck}
                  className="rounded-[var(--rr)] bg-[var(--btnp)] px-3 py-2 text-sm font-medium text-[var(--btnpt)]"
                >
                  {i18n.t("mobile.create.newRequest")}
                </button>
              )}
              {requestVerify.phase === "confirmed" && (
                <>
                  <p className="text-xs text-[var(--mut)]">
                    {i18n.t("mobile.create.requestStatusConfirmed")}
                  </p>
                  <button
                    type="button"
                    data-testid="create-view-session"
                    onClick={viewConfirmedSession}
                    className="block text-sm underline"
                  >
                    {i18n.t("mobile.create.nativeViewSession")}
                  </button>
                  {verifyWaitHint && (
                    <p
                      data-testid="create-verify-wait-hint"
                      className="text-xs text-amber-600 dark:text-amber-400"
                    >
                      {i18n.t("mobile.create.confirmedWaitingBoard")}
                    </p>
                  )}
                </>
              )}
            </section>
          )}

          {reviewing && !requestVerify && (
            <div data-testid="create-review">
              <form
                id="create-review-form"
                data-testid="create-review-form"
                className="space-y-3"
                onSubmit={(e) => {
                  e.preventDefault();
                  void handleSubmit();
                }}
              >
                <div>
                  <div className="text-xs text-[var(--mut)]">
                    {i18n.t("mobile.create.reviewHostLabel")}
                  </div>
                  <div
                    data-testid="create-review-host"
                    className="mt-0.5 text-sm font-medium break-all"
                  >
                    {reviewHostName}
                  </div>
                </div>
                <div>
                  <div className="text-xs text-[var(--mut)]">
                    {i18n.t("mobile.create.reviewToolLabel")}
                  </div>
                  <div data-testid="create-review-tool" className="mt-0.5 text-sm font-medium">
                    {tool !== null ? toolLabel(tool) : ""}
                  </div>
                </div>
                <div>
                  <div className="text-xs text-[var(--mut)]">
                    {i18n.t("mobile.create.reviewDirLabel")}
                  </div>
                  {/* 完整目录逐字展示（可选中/换行，绝不只给截断单行） */}
                  <div
                    data-testid="create-review-path"
                    title={effectivePath}
                    className="mt-1 rounded-[var(--rr)] border border-[var(--cb)] bg-[var(--cbg)] px-3 py-2 [font-family:var(--font-mono)] text-xs break-all whitespace-pre-wrap select-all"
                  >
                    {effectivePath}
                  </div>
                </div>
                <div>
                  <div className="text-xs text-[var(--mut)]">
                    {i18n.t("mobile.create.reviewFirstMessageLabel")}
                  </div>
                  <div
                    data-testid="create-review-first-message"
                    className="mt-1 rounded-[var(--rr)] border border-[var(--cb)] bg-[var(--cbg)] px-3 py-2 text-sm break-all whitespace-pre-wrap select-all"
                  >
                    {outgoingFirstMessage || i18n.t("mobile.create.nativeFirstEmpty")}
                  </div>
                  {outgoingFirstMessage && firstMessage.trim() === "" && (
                    <p
                      data-testid="create-review-default-first"
                      className="mt-1 text-xs text-[var(--mut)]"
                    >
                      {i18n.t("mobile.create.reviewDefaultFirst")}
                    </p>
                  )}
                </div>
              </form>

              {formYellow && activeHint}
              <div className="mt-4 flex flex-wrap gap-2">
                <button
                  type="button"
                  data-testid="create-review-back"
                  disabled={submitting}
                  onClick={onBack}
                  className="flex-1 rounded-[var(--rr)] border border-[var(--cb)] p-2"
                >
                  {i18n.t("mobile.create.backToEdit")}
                </button>
                <button
                  type="submit"
                  form="create-review-form"
                  data-testid="create-confirm"
                  className="flex-1 rounded-[var(--rr)] bg-[var(--btnp)] p-2 text-[var(--btnpt)] disabled:opacity-40"
                  disabled={disabled || submitting}
                >
                  {i18n.t(
                    submitting ? "mobile.create.startingCreate" : "mobile.create.confirmCreate"
                  )}
                </button>
              </div>
            </div>
          )}
        </>
      ) : deviceInvalid ? (
        // 评审修复④：进度轮询/提交遇 403 = 设备 cookie 判废——停拍并如实指向
        // 重新配对（与 no_task 的「主机重启」语义分列）
        <>
          <p
            data-testid="create-error"
            className="mb-3 rounded-[var(--rr)] bg-red-500/10 px-3 py-2 text-xs text-red-700 dark:text-red-400"
          >
            {i18n.t("mobile.create.deviceInvalid")}
          </p>
          <div className="flex gap-2">
            <button
              type="button"
              data-testid="create-retry"
              onClick={() => {
                backToForm();
                onBack();
              }}
              className="flex-1 rounded-[var(--rr)] bg-[var(--btnp)] px-3 py-2 text-sm font-medium text-[var(--btnpt)]"
            >
              {i18n.t("mobile.create.backRetry")}
            </button>
            <button
              type="button"
              onClick={onClose}
              className="flex-1 rounded-[var(--rr)] border border-[var(--cb)] bg-[var(--cbg)] px-3 py-2 text-sm"
            >
              {i18n.t("mobile.create.close")}
            </button>
          </div>
        </>
      ) : noTask ? (
        // 404 no_task：兔维斯 重启丢内存任务簿（或 taskId 非法）——如实告知 + 回表单重试
        <>
          <p
            data-testid="create-error"
            className="mb-3 rounded-[var(--rr)] bg-red-500/10 px-3 py-2 text-xs text-red-700 dark:text-red-400"
          >
            {i18n.t("mobile.create.taskStale")}
          </p>
          <div className="flex gap-2">
            <button
              type="button"
              data-testid="create-retry"
              onClick={() => {
                backToForm();
                onBack();
              }}
              className="flex-1 rounded-[var(--rr)] bg-[var(--btnp)] px-3 py-2 text-sm font-medium text-[var(--btnpt)]"
            >
              {i18n.t("mobile.create.backRetry")}
            </button>
            <button
              type="button"
              onClick={onClose}
              className="flex-1 rounded-[var(--rr)] border border-[var(--cb)] bg-[var(--cbg)] px-3 py-2 text-sm"
            >
              {i18n.t("mobile.create.close")}
            </button>
          </div>
        </>
      ) : phase === "failed" ? (
        // 失败：后端 detail 即分阶段中文现场（api.rs fail_create_task 逐码产出中文，
        // 终端窗口保留时附「保留供查看现场」减压指引）——展示原文，不二次转译
        <>
          <p
            data-testid="create-phase"
            className="mb-2 text-sm font-medium text-red-600 dark:text-red-400"
          >
            {createPhaseLabel("failed")}
          </p>
          <p
            data-testid="create-detail"
            className="mb-4 rounded-[var(--rr)] bg-red-500/10 px-3 py-2 text-xs text-red-700 dark:text-red-400"
          >
            {detail ?? i18n.t("mobile.create.failedFallback")}
          </p>
          <div className="flex gap-2">
            <button
              type="button"
              data-testid="create-retry"
              onClick={() => {
                backToForm();
                onBack();
              }}
              className="flex-1 rounded-[var(--rr)] bg-[var(--btnp)] px-3 py-2 text-sm font-medium text-[var(--btnpt)]"
            >
              {i18n.t("mobile.create.retry")}
            </button>
            <button
              type="button"
              onClick={onClose}
              className="flex-1 rounded-[var(--rr)] border border-[var(--cb)] bg-[var(--cbg)] px-3 py-2 text-sm"
            >
              {i18n.t("mobile.create.close")}
            </button>
          </div>
        </>
      ) : phase === "done" && windowUnverified ? (
        // 起窗型终态不可核对：旧服务端只交付了「已请求开窗」，没有真实 SID。
        // 这不是成功，也不是普通创建（无会话可导航）——给出可解释失败与返回重试，
        // 绝不渲染成功文案、绝不跳转。
        <>
          <p
            data-testid="create-phase"
            className="mb-2 text-sm font-medium text-red-600 dark:text-red-400"
          >
            {createPhaseLabel("failed")}
          </p>
          <p
            data-testid="create-error"
            className="mb-4 rounded-[var(--rr)] bg-red-500/10 px-3 py-2 text-xs text-red-700 dark:text-red-400"
          >
            {i18n.t("mobile.create.createRequestFailed")}
          </p>
          <div className="flex gap-2">
            <button
              type="button"
              data-testid="create-retry"
              onClick={() => {
                backToForm();
                onBack();
              }}
              className="flex-1 rounded-[var(--rr)] bg-[var(--btnp)] px-3 py-2 text-sm font-medium text-[var(--btnpt)]"
            >
              {i18n.t("mobile.create.retry")}
            </button>
            <button
              type="button"
              onClick={onClose}
              className="flex-1 rounded-[var(--rr)] border border-[var(--cb)] bg-[var(--cbg)] px-3 py-2 text-sm"
            >
              {i18n.t("mobile.create.close")}
            </button>
          </div>
        </>
      ) : phase === "done" ? (
        // 完成：sessionId 在场 → 等看板见新卡自动跳（导航 effect）；不在场/超时 →
        // 如实提示去看板查看。detail（codex hooks 信任提示）在 done 相也要展示
        <>
          <p
            data-testid="create-phase"
            className="mb-2 text-sm font-medium text-green-600 dark:text-green-400"
          >
            {createPhaseLabel("done")}
          </p>
          {detail && (
            <p
              data-testid="create-detail"
              className="mb-3 rounded-[var(--rr)] bg-sky-500/10 px-3 py-2 text-xs text-sky-700 dark:text-sky-400"
            >
              {detail}
            </p>
          )}
          {sessionId === null || dismissedWhileTracking ? (
            <>
              <p className="text-sm text-[var(--mut)]">{i18n.t("mobile.create.createdGoBoard")}</p>
              <button
                type="button"
                data-testid="create-check-board"
                className="mt-3 text-sm underline"
                onClick={() => {
                  onActivityChange?.(false);
                  onClose();
                }}
              >
                {i18n.t("mobile.create.checkBoard")}
              </button>
            </>
          ) : waitHint ? (
            <>
              <p
                data-testid="create-wait-hint"
                className="mb-3 text-sm text-amber-600 dark:text-amber-400"
              >
                {i18n.t("mobile.create.waitHint")}
              </p>
              <button
                type="button"
                onClick={onClose}
                className="w-full rounded-[var(--rr)] border border-[var(--cb)] bg-[var(--cbg)] px-3 py-2 text-sm"
              >
                {i18n.t("mobile.create.close")}
              </button>
            </>
          ) : (
            <p className="text-sm text-[var(--mut)]">{i18n.t("mobile.create.waitingAutoOpen")}</p>
          )}
        </>
      ) : (
        // 进行中：相名中文映射 + detail（有值即展示）+ 可取消（如实告知后端继续跑）
        <>
          {receiptYellow && activeHint}
          <p data-testid="create-phase" className="mb-2 text-sm font-medium">
            {phase === null
              ? i18n.t("mobile.create.phaseFetchingProgress")
              : createPhaseLabel(phase)}
          </p>
          {detail && (
            <p data-testid="create-detail" className="mb-3 text-xs text-[var(--mut)]">
              {detail}
            </p>
          )}
          {stalledHint && (
            <p
              data-testid="create-stalled-hint"
              className="mb-3 rounded-[var(--rr)] bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-400"
            >
              {i18n.t("mobile.create.stalledHint")}
            </p>
          )}
          <button
            type="button"
            data-testid="create-cancel"
            onClick={() => {
              backToForm(i18n.t("mobile.create.cancelledNotice"));
              onBack();
            }}
            className="w-full rounded-[var(--rr)] border border-[var(--cb)] bg-[var(--cbg)] px-3 py-2 text-sm"
          >
            {i18n.t("mobile.create.cancelTracking")}
          </button>
          <p className="mt-2 text-xs text-[var(--mut)]">{i18n.t("mobile.create.cancelFootnote")}</p>
        </>
      )}
    </div>
  );
}
