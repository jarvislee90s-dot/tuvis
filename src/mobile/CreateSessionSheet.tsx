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
  fetchHost,
  type CreateProjectView,
} from "./api";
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
  path_too_long: "mobile.create.rejectPathTooLong",
};

/** reasonCode → 分诊文案（渲染/提交期现取）：码不在表内 → null（调用侧通用兜底） */
function createRejectLabel(reasonCode: string): string | null {
  const key = CREATE_REJECT_LABEL_KEYS[reasonCode];
  return key !== undefined ? i18n.t(key) : null;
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
  const platformUnsupported = hostPlatform !== null && hostPlatform !== "windows";
  const platformUnsupportedText = platformUnsupported
    ? i18n.t("mobile.create.platformUnsupported", { platform: hostPlatform })
    : null;
  const canSubmit =
    tool !== null && !toolBlocked && !platformUnsupported && !!effectivePath && !submitting;
  // 核对页的启动闸：host 名单晚到导致已选工具失效（或平台不支持）时，确认按钮
  // 必须立刻禁用并说明原因
  const reviewToolUnavailable = tool === null || toolBlocked || platformUnsupported;
  // 核对页展示的实际首句：留空 → 后端缺省 hi（本地显式展示，不让默认值隐形）
  const outgoingFirstMessage = firstMessage.trim() || "hi";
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
          setFormError(i18n.t("mobile.create.conflictTaskActive"));
        } else if (r.kind === "host_changed") {
          setFormError(i18n.t("mobile.workspace.hostIdentityPending"));
        } else {
          // 后端 reason（定位详情，如黑名单命中段+所属表）优先于本地码表——
          // 修复批 I1：定位信息直达用户，缺省再按码表/兜底（评审建议形态）
          setFormError(
            r.reasonCode
              ? (r.reason ??
                  createRejectLabel(r.reasonCode) ??
                  i18n.t("mobile.create.rejectFallback", { code: r.reasonCode }))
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
        const r = await fetchCreateStatus(
          requestId,
          reviewHostId ?? undefined,
          tool ?? undefined,
          reviewPath
        );
        if (!alive || !isPairingEpochCurrent(pairingEpochAtStart)) return;
        if ("kind" in r) {
          // 原请求可能尚在受理途中。404 只代表这一拍未查到，不是允许重建的
          // 明确失败；保留原上下文并继续按 host + requestId + tool 核对。
          setNoTask(true);
          setAcceptanceUnknown(true);
        } else if (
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
          setDetail(r.detail);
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
          disabled={!canSubmit}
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
                  <h3 className="mb-2 text-sm font-medium">{i18n.t("mobile.create.sectionDir")}</h3>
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

                {/* 首句：占位 hi；留空 → 核对页显式展示默认 hi、请求体省键 */}
                <section className="mb-4">
                  <h3 className="mb-2 text-sm font-medium">
                    {i18n.t("mobile.create.sectionFirstMessage")}
                  </h3>
                  <input
                    type="text"
                    data-testid="create-first-message"
                    placeholder="hi"
                    value={firstMessage}
                    onChange={(e) => setFirstMessage(e.target.value)}
                    className="w-full rounded-[var(--rr)] border border-[var(--cb)] bg-[var(--cbg)] px-3 py-2 text-sm text-[var(--tx)] placeholder:text-[var(--mut)]"
                  />
                  <p className="mt-1 text-xs text-[var(--mut)]">
                    {i18n.t("mobile.create.firstMessageHint")}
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
              <p className="text-xs text-[var(--mut)]">{i18n.t("mobile.create.cancelFootnote")}</p>
            </>
          )}
        </div>
        <footer
          data-testid="create-footer"
          className="flex-none border-t border-[var(--cb)] px-4 py-3"
        >
          {footer}
        </footer>
      </section>
    </div>
  );
}
