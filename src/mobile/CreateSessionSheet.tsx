// 新建会话 UI（Phase C C11）：表单（工具四选 + 目录候选/手填 + 首句）→ 提交 →
// 2s 轮询进度 → done 看板见新卡后复用既有导航跳详情。全屏浮层形态对齐
// FilePreview 全屏态（fixed inset-0 z-50）；文案走 mobile.create.* 双语键
// （语言自适应 M5，语言切换随 Board 重渲染即时生效）。数据源三方法均为 C10
// 客户端（api.ts「Phase C C10」段）：
// fetchCreateProjects(7) / createSession（400/409 走返回值，非异常）/
// fetchCreateStatus（404 走类型化 no_task）。样式消费 mobile.css 语义 token
// （--pg/--cbg/--cb/--tx/--mut/--bub/--btnp/--btnpt/--rr/--font-ui）：日/夜与
// 六皮肤/字体/圆角随桌面外观配置器生效；状态语义色（红/黄/绿/sky）按仓内
// 「状态色不随皮肤」口径保留裸 Tailwind 色。
import { useCallback, useEffect, useRef, useState } from "react";
import i18n from "@/i18n";
import {
  ApiError,
  createSession,
  fetchCreateProjects,
  fetchCreateStatus,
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
import type { AgentType, Session } from "@/types/session";

/** 新建会话 v1 工具面（计划 §C11）：固定四选；其余工具不在本入口提供 */
const CREATE_TOOLS = ["claude", "codex", "kimi", "opencode"] as const;

/** 最近项目快捷 chips 上限：chips 是加速器非信息面（候选列表才是全量信息面），
 *  后端已按最近活跃降序，只取前 8 个铺顶部横滚行 */
const CREATE_RECENT_CHIPS_MAX = 8;

/** 进度轮询节奏（计划权威：2s） */
const CREATE_POLL_MS = 2000;

/** 停滞提示阈值（评审 P1-8，2026-10-03）：后端管线总预算 90s，前端取 120s
 * （预算 + 轮询/网络裕量）仍未到终态 → 如实提示「可能异常」；**只提示不停拍**——
 * 主机进程死亡（非重启）时收不到后端 failed，靠这条把无限轮询的悬置态说破 */
const CREATE_STALLED_HINT_MS = 120_000;

/** done 后等待看板快照出现新卡的时限：超时不再等，如实提示去看板查看
 *  （不伪造 Session 字段强行跳转——快照没有就不装作有） */
const WAIT_BOARD_MS = 15_000;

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

/** POST /session-create 409 的 reasonCode → 分诊文案的 i18n 键（H14 O1 修复：
 *  此前所有 409 一律折叠为「创建任务进行中」——策略门拒绝 OC_LEGACY_DISABLED
 *  的明确原因未直达用户，误导性进行时态。与 400 码表同构分诊；码不在表内
 *  （含裸单飞 {"error":"conflict"}）→ 调用侧按既有单飞文案兜底不变） */
const CREATE_CONFLICT_LABEL_KEYS: Record<string, string> = {
  OC_LEGACY_DISABLED: "mobile.create.conflictLegacyDisabled",
  opencode_window_delivery_unknown: "mobile.create.openCodeWindowUnknown",
  opencode_window_request_conflict: "mobile.create.openCodeWindowUnknown",
};

/** 409 reasonCode → 分诊文案（提交期现取）：码不在表内 → null（单飞兜底） */
function createConflictLabel(reasonCode: string | undefined): string | null {
  if (reasonCode === undefined) return null;
  const key = CREATE_CONFLICT_LABEL_KEYS[reasonCode];
  return key !== undefined ? i18n.t(key) : null;
}

/** 黄字（表单与回执共用文案，≥1 语义）的 i18n 键：选中/创建的工具在该目录已有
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
  /** 既有导航复用（App.setSelected）：done + 看板见新卡时以真实 Session 调用，
   *  不新造路由。缺省（Board 测试等旧用法）时只关闭不跳转 */
  onOpenSession?: (session: Session) => void;
  onClose: () => void;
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

function readOpenCodePendingMap(): Record<string, string> {
  try {
    const parsed: unknown = JSON.parse(
      globalThis.localStorage.getItem(OPENCODE_TERMINAL_PENDING_STORAGE) ?? "null"
    );
    if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const map: Record<string, string> = {};
    for (const [directory, id] of Object.entries(parsed as Record<string, unknown>)) {
      if (typeof id === "string" && OPENCODE_REQUEST_ID_PATTERN.test(id)) map[directory] = id;
    }
    return map;
  } catch {
    // 破损缓存不能复用请求 ID（按无记录处理）。
    return {};
  }
}

/** 写入按目录映射；返回是否**确认落盘**（setItem 抛错 = 未写入；写后回读不等
 *  也视为未写入）。提交前必须由调用方确认，否则本次 POST 的 requestId 在重开
 *  后无从复用，等于允许第二次起窗。 */
function writeOpenCodePendingMap(map: Record<string, string>): boolean {
  const serialized = JSON.stringify(map);
  try {
    globalThis.localStorage.setItem(OPENCODE_TERMINAL_PENDING_STORAGE, serialized);
  } catch {
    return false;
  }
  try {
    return globalThis.localStorage.getItem(OPENCODE_TERMINAL_PENDING_STORAGE) === serialized;
  } catch {
    return false;
  }
}

/** 读取该目录的待核对请求 id；迁移旧 sessionStorage 单条记录（同目录才采纳）。 */
function readOpenCodePendingId(directory: string): string | null {
  const map = readOpenCodePendingMap();
  const stored = map[directory];
  if (stored) return stored;
  try {
    const legacy = JSON.parse(
      globalThis.sessionStorage.getItem(OPENCODE_TERMINAL_PENDING_LEGACY_KEY) ?? "null"
    ) as { directory?: unknown; id?: unknown } | null;
    if (
      legacy !== null &&
      typeof legacy === "object" &&
      legacy.directory === directory &&
      typeof legacy.id === "string" &&
      OPENCODE_REQUEST_ID_PATTERN.test(legacy.id)
    ) {
      map[directory] = legacy.id;
      // 仅在按目录映射确认落盘后才删除旧单条记录；未落盘则保留旧记录（下次仍可
      // 迁移），本次仍返回同一 id，由提交前的持久性闸决定是否允许 POST。
      if (writeOpenCodePendingMap(map)) {
        globalThis.sessionStorage.removeItem(OPENCODE_TERMINAL_PENDING_LEGACY_KEY);
      }
      return legacy.id;
    }
  } catch {
    // 旧记录破损：不迁移、不使用。
  }
  return null;
}

/** 记住该目录的请求 id；返回是否确认落盘（false = 不得据此发 POST）。 */
function rememberOpenCodePendingId(directory: string, id: string): boolean {
  const map = readOpenCodePendingMap();
  map[directory] = id;
  return writeOpenCodePendingMap(map);
}

/** 只清该目录的**这一条**记录（done + 真实 SID 才算已知成功；同目录后续别的 id
 *  与其它目录的记录均原样保留）。 */
function forgetOpenCodePendingId(directory: string, id: string): void {
  const map = readOpenCodePendingMap();
  if (map[directory] !== id) return;
  delete map[directory];
  writeOpenCodePendingMap(map);
}

function readStoredOpenCodeRequest(): string | null {
  try {
    const value = globalThis.localStorage.getItem(OPENCODE_CREATE_REQUEST_STORAGE);
    return value && /^[a-f0-9]{32}$/.test(value) ? value : null;
  } catch {
    return null;
  }
}

export default function CreateSessionSheet({
  enabledTools,
  installedTools,
  boardSessions,
  onOpenSession,
  onClose,
}: CreateSessionSheetProps) {
  // ---- 表单态（重试/取消回表单时全部保留——重填成本高的项不清） ----
  const [tool, setTool] = useState<AgentType | null>(null);
  // null = 候选拉取中；[] + projectsFailed = 拉取失败/403（静默降级手填，不阻塞表单）
  const [projects, setProjects] = useState<CreateProjectView[] | null>(null);
  const [projectsFailed, setProjectsFailed] = useState(false);
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [manualMode, setManualMode] = useState(false);
  const [manualPath, setManualPath] = useState("");
  const [firstMessage, setFirstMessage] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [nativeRequestId, setNativeRequestId] = useState(readStoredOpenCodeRequest);
  const [nativeReceipt, setNativeReceipt] = useState<OpenCodeCreateReceipt | null>(null);
  const [nativeMissing, setNativeMissing] = useState(false);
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
  // 相对时长基准时钟：面板为瞬态界面，挂载时取一次即可（react-hooks/purity：
  // 禁止渲染期直接调 Date.now，Board 同模式）
  const [now] = useState(() => Date.now());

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

  const effectivePath = manualMode ? manualPath.trim() : selectedPath;
  // 表单黄字数据源：仅候选路径有 activeTools；手填路径无数据 → 不显示（计划权威）
  const activeProject =
    !manualMode && selectedPath !== null
      ? projects?.find((p) => p.path === selectedPath)
      : undefined;
  const formYellow =
    tool !== null && activeProject !== undefined && activeProject.activeTools.includes(tool);
  const canSubmit = tool !== null && !!effectivePath && !submitting;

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

  const clearNativeRequest = useCallback(() => {
    globalThis.localStorage.removeItem(OPENCODE_CREATE_REQUEST_STORAGE);
    setNativeRequestId(null);
    setNativeReceipt(null);
    setNativePreview(null);
    setNativeMissing(false);
    setFormError(null);
  }, []);

  useEffect(() => {
    const requestId = readStoredOpenCodeRequest();
    if (!requestId) return;
    let current = true;
    readOpenCodeCreateReceipt(requestId)
      .then((receipt) => {
        if (!current || nativeWriteInFlight.current) return;
        setNativeReceipt(receipt);
        setNativeMissing(receipt === null);
      })
      .catch(() => {
        if (current) setFormError(i18n.t("mobile.create.nativeCheckFailed"));
      });
    return () => {
      current = false;
    };
  }, []);

  const checkNativeRequest = async (
    recover: boolean,
    candidateToken?: string,
    verifyOnly = false
  ) => {
    if (!nativeRequestId || nativeWriteInFlight.current) return;
    nativeWriteInFlight.current = true;
    setSubmitting(true);
    setFormError(null);
    try {
      const receipt = recover
        ? await recoverOpenCodeCreatedSession(nativeRequestId, candidateToken, verifyOnly)
        : await readOpenCodeCreateReceipt(nativeRequestId);
      setNativeReceipt(receipt);
      setNativeMissing(receipt === null);
    } catch (error) {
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
    if (!nativeRequestId || nativeWriteInFlight.current) return;
    nativeWriteInFlight.current = true;
    setSubmitting(true);
    setFormError(null);
    try {
      setNativePreview(await previewOpenCodeCreateRecovery(nativeRequestId));
    } catch {
      setFormError(i18n.t("mobile.create.nativeCheckFailed"));
    } finally {
      nativeWriteInFlight.current = false;
      setSubmitting(false);
    }
  };

  const handleSubmit = useCallback(async () => {
    if (tool === null || !effectivePath || nativeWriteInFlight.current) return;
    // 首句预检（评审修复⑥）：与后端 MAX_SEND_CHARS 同标尺（10k）——后端超长回裸
    // bad_request（无 reasonCode），预检给可读提示且免一次必然失败的往返
    if (firstMessage.trim().length > 10000) {
      setFormError(i18n.t("mobile.create.firstMessageTooLong"));
      return;
    }
    setSubmitting(true);
    setFormError(null);
    setNotice(null);
    // 新一轮提交重置「本轮待核对记录」引用；存储里的按目录记录不受影响。
    taskPendingRequest.current = null;
    try {
      let windowRequestId: string | undefined;
      if (tool === "opencode") {
        // 在发出任一创建 POST 前确定路径；原生失败后不得改走旧创建。
        nativeWriteInFlight.current = true;
        const preflight = new AbortController();
        policyRequest.current = preflight;
        const timer = setTimeout(() => preflight.abort(), 5_000);
        const routing = await fetchOpenCodePolicy(preflight.signal).finally(() =>
          clearTimeout(timer)
        );
        if (policyRequest.current !== preflight) return;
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
          const requestId = newOpenCodeCreateRequestId();
          globalThis.localStorage.setItem(OPENCODE_CREATE_REQUEST_STORAGE, requestId);
          setNativeRequestId(requestId);
          setNativeMissing(false);
          const receipt = await createOpenCodeNativeSession(
            requestId,
            effectivePath,
            firstMessage.trim()
          );
          setNativeReceipt(receipt);
          return;
        }
        // 按目录取回待核对请求 id（A 提交结果未知 → 选 B → 回 A 重提，A 复用同一
        // id，服务端据此去重；本地只记 id，不自动重发）。
        if (windowRequest.current?.directory !== effectivePath) {
          windowRequest.current = {
            directory: effectivePath,
            id: readOpenCodePendingId(effectivePath) ?? newOpenCodeCreateRequestId(),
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
      }
      const r = await createSession({
        tool,
        projectPath: effectivePath,
        ...(windowRequestId ? { requestId: windowRequestId } : {}),
        // 首句留空 → 省键（JSON.stringify 跳过 undefined），后端缺省探针 hi
        ...(firstMessage.trim() ? { firstMessage: firstMessage.trim() } : {}),
      });
      if ("kind" in r) {
        // 400/409 是类型化返回值（业务流，非异常）——分診文案后留在表单可改可重试
        if (r.kind === "conflict") {
          // H14 O1：按 reasonCode 分诊（码表映射的明确文案，如策略门禁旧链的
          // 原因 + 指向桌面端）——码表外（裸单飞占用）回落既有「进行中」文案；
          // 服务端 reason 原串含机器前缀，不直接上屏（H05 纪律）
          setFormError(
            createConflictLabel(r.reasonCode) ?? i18n.t("mobile.create.conflictTaskActive")
          );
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
      if (
        tool === "opencode" &&
        e instanceof ApiError &&
        (e.status === 400 || e.status === 409) &&
        !e.data?.requestId
      ) {
        // 结构化前置拒绝发生在创建账本占位前，表单可修改后重新提交。
        if (typeof e.data?.reasonCode === "string") {
          clearNativeRequest();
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
      } else {
        // ApiError（5xx/网络）：通用文案（Board 会话通道会统一判废 403 会话态）
        setFormError(i18n.t("mobile.create.createRequestFailed"));
      }
    } finally {
      policyRequest.current = null;
      nativeWriteInFlight.current = false;
      setSubmitting(false);
    }
  }, [tool, effectivePath, firstMessage, clearNativeRequest]);

  // 进度轮询（2s，挂入即拍）：终态（done/failed）与失效（no_task）即停；
  // 单拍网络异常不终止——任务在主机侧继续跑，兔维斯 重启会以 404 no_task 判定，
  // 不因一次抖动放弃跟踪（fetchSessionMessages「本层无状态」同纪律）
  useEffect(() => {
    if (taskId === null) return;
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const poll = async () => {
      let scheduleNext = true;
      try {
        const r = await fetchCreateStatus(taskId);
        if (!alive) return;
        if ("kind" in r) {
          scheduleNext = false;
          setNoTask(true);
        } else {
          setPhase(r.phase);
          setDetail(r.detail);
          setSessionId(r.sessionId);
          // 旧服务端共享创建在纯起窗路径上以 done 且无真实 SID 收口（windowRequested
          // 只是过程标记）。真实 SID 才是成功：无 SID 的 done 按「不可核对」失败处置，
          // 停止轮询并给出返回重试，不渲染成功文案、不导航。
          if (r.phase === "done" && r.sessionId === null && tool === "opencode") {
            setWindowUnverified(true);
          }
          if (
            (r.phase === "done" && r.sessionId !== null) ||
            (r.phase === "failed" && r.retryableBeforeLaunch === true)
          ) {
            // 仅确认成功或主机证明没有启动时，清除匹配目录和 ID 的待核对记录。
            const pending = taskPendingRequest.current;
            if (pending !== null) {
              forgetOpenCodePendingId(pending.directory, pending.id);
              if (
                windowRequest.current !== null &&
                windowRequest.current.directory === pending.directory &&
                windowRequest.current.id === pending.id
              ) {
                windowRequest.current = null;
              }
              taskPendingRequest.current = null;
            }
          }
          if (r.phase === "done" || r.phase === "failed") scheduleNext = false;
        }
      } catch (e) {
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
  }, [taskId, tool]);

  // done + sessionId → 看板快照见新卡才跳：以快照里的真实 Session 对象复用既有
  // 导航（onOpenSession = App.setSelected），不新造路由、不伪造字段。快照未到时
  // 等 Board 的 SSE/轮询把 boardSessions 推新（本组件零额外轮询），至多 WAIT_BOARD_MS
  useEffect(() => {
    if (phase !== "done" || sessionId === null || navigatedRef.current) return;
    const hit = boardSessions.find((s) => s.agentType === tool && s.id === sessionId);
    if (!hit) return;
    navigatedRef.current = true;
    onOpenSession?.(hit);
    onClose();
  }, [phase, sessionId, boardSessions, tool, onOpenSession, onClose]);

  // done 后的上板等待时限：超时置如实提示（不阻断——上板晚到仍走上方 effect 跳转）
  useEffect(() => {
    if (phase !== "done" || sessionId === null) return;
    setWaitHint(false);
    const t = setTimeout(() => setWaitHint(true), WAIT_BOARD_MS);
    return () => clearTimeout(t);
  }, [phase, sessionId]);

  /** 终态/失效/取消 → 回表单（已填项保留）；msg 为中性提示（取消跟踪用） */
  const backToForm = useCallback((msg?: string) => {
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

  const activeHint = (
    <p
      data-testid="create-active-hint"
      className="mb-3 rounded-[var(--rr)] bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-400"
    >
      {i18n.t(ACTIVE_HINT_KEY)}
    </p>
  );

  return (
    <div
      data-testid="create-sheet"
      className="fixed inset-0 z-50 flex flex-col bg-[var(--pg)] [font-family:var(--font-ui)] text-[var(--tx)]"
    >
      <header className="flex items-center justify-between border-b border-[var(--cb)] px-4 py-3">
        <h2 className="text-base font-semibold">{i18n.t("mobile.create.title")}</h2>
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
      <div className="flex-1 overflow-y-auto px-4 py-4">
        {nativeRequestId ? (
          <section className="space-y-3" data-testid="opencode-create-receipt">
            <p role="status" className="font-medium">
              {i18n.t(
                `mobile.create.nativeWindow.${
                  nativeReceipt?.creation === "unconfirmed" && nativeReceipt.window === "created"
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
            {nativeReceipt?.firstSentenceStatus && (
              <p className="text-sm">
                {i18n.t(
                  nativeReceipt.firstSentenceStatus === "confirmed"
                    ? "mobile.create.nativeFirstSent"
                    : "mobile.create.nativeFirstPending"
                )}
              </p>
            )}
            {nativeReceipt?.sessionId &&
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
            {nativeReceipt?.sessionId && nativeReceipt.window !== "blocked" && (
              <button
                type="button"
                disabled={submitting}
                onClick={() => void checkNativeRequest(true)}
                className="ml-2 rounded-[var(--rr)] border border-[var(--cb)] px-3 py-2 text-sm"
              >
                {i18n.t("mobile.create.nativeCheckWindow")}
              </button>
            )}
            {nativeReceipt?.sessionId &&
              boardSessions.find(
                (session) =>
                  session.id === nativeReceipt.sessionId && session.agentType === "opencode"
              ) && (
                <button
                  type="button"
                  className="block text-sm underline"
                  onClick={() => {
                    const session = boardSessions.find(
                      (item) => item.id === nativeReceipt.sessionId && item.agentType === "opencode"
                    );
                    if (session) {
                      onOpenSession?.(session);
                      onClose();
                    }
                  }}
                >
                  {i18n.t("mobile.create.nativeViewSession")}
                </button>
              )}
            {nativeReceipt?.window === "opened" &&
              (!nativeReceipt.firstSentenceStatus ||
                nativeReceipt.firstSentenceStatus === "confirmed") && (
                <button
                  type="button"
                  className="block text-sm underline"
                  onClick={clearNativeRequest}
                >
                  {i18n.t("mobile.create.nativeNew")}
                </button>
              )}
          </section>
        ) : taskId === null ? (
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

            {/* 工具四选：受管名单之外置灰标「未启用」（host.enabledTools，Board P8d
                同源）；安装探测之外置灰标「未安装」（host.installedTools，P1-9）——
                两名单分列，文案可辨（服务端 400 tool_unavailable 兜底统一覆盖） */}
            <section className="mb-4">
              <h3 className="mb-2 text-sm font-medium">{i18n.t("mobile.create.sectionTools")}</h3>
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
                <p className="text-xs text-[var(--mut)]">{i18n.t("mobile.create.dirLoading")}</p>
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
                          {p.tools.map((t) => toolLabel(t)).join(i18n.t("mobile.common.listSep"))}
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
                <p data-testid="create-selected-path" className="mt-1 text-xs text-[var(--mut)]">
                  {i18n.t("mobile.create.selectedPath", { path: selectedPath })}
                </p>
              )}
            </section>

            {/* 四工具同口径：留空由服务端按默认「hi」物化，显式首句原样透传。 */}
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

            {formYellow && activeHint}

            <button
              type="button"
              data-testid="create-submit"
              disabled={!canSubmit}
              onClick={() => void handleSubmit()}
              className="w-full rounded-[var(--rr)] bg-[var(--btnp)] px-3 py-2 text-sm font-medium text-[var(--btnpt)] disabled:opacity-40"
            >
              {i18n.t(submitting ? "mobile.create.submitting" : "mobile.create.submit")}
            </button>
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
                onClick={() => backToForm()}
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
                onClick={() => backToForm()}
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
                onClick={() => backToForm()}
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
                onClick={() => backToForm()}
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
            {sessionId === null ? (
              <p className="text-sm text-[var(--mut)]">{i18n.t("mobile.create.createdGoBoard")}</p>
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
              onClick={() => backToForm(i18n.t("mobile.create.cancelledNotice"))}
              className="w-full rounded-[var(--rr)] border border-[var(--cb)] bg-[var(--cbg)] px-3 py-2 text-sm"
            >
              {i18n.t("mobile.create.cancelTracking")}
            </button>
            <p className="mt-2 text-xs text-[var(--mut)]">
              {i18n.t("mobile.create.cancelFootnote")}
            </p>
          </>
        )}
      </div>
    </div>
  );
}
