import { newOpenCodeCreateRequestId } from "./opencodeNativeApi";
import { CopyButton } from "./CopyableTextBlock";
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import {
  ArrowDownToLine,
  ArrowUpToLine,
  ChevronDown,
  ChevronRight,
  FoldVertical,
  UnfoldVertical,
} from "lucide-react";
import i18n from "@/i18n";
import {
  ApiError,
  deleteArchivedSession,
  fetchSessionMessages,
  fetchSessionOpenStatus,
  sessionOpen,
  unhideSession,
  type ArchivedSession,
  type SessionMessage,
} from "./api";
// 复用既有导出（勿自造）：statusLabel 状态显示名（M5 Task 7 键化后现取）/ formatRelativeTime 相对时间
import { formatRelativeTime, statusLabel } from "./board-logic";
import { chipLabel } from "./archive-logic";
// C09/UI-4：折叠资格、摘要与分页稳定身份共用 message-fold 的单一来源；
// 正文渲染与活会话同源（Markdown/代码/工具参数），只读模式不产生文件入口。
import { collapsedLabel, isProcessFoldable, stableMessageKeys } from "./message-fold";
import { useMessageRenderers } from "./message-render";
import { currentRemotePreferences, subscribeRemotePreferences } from "./remote-preferences";
import { JUMP_SHOW_THRESHOLD_PX } from "./SessionDetail";
import { resumeUnavailableReason, resumeUnsupportedReason } from "./resume-gate";
import { currentPairingEpoch, isPairingEpochCurrent } from "./pairing-epoch";

/** 归档详情单次拉取条数（与活会话详情默认 limit 同标尺；truncated 即有更早内容未载） */
const ARCHIVE_PAGE_LIMIT = 200;
/** limit 翻倍上限（与活会话 load-more 同标尺）：到达后不再提供「加载更早消息」 */
const MAX_LIMIT = 1000;

/** 归档正文没有文件面板/授权预览端点：始终用空文件集，不按路径猜可点目标。 */
const EMPTY_FILES = new Set<string>();

/** 恢复失败文案分诊（评审 Minor：归档语境哨兵引导）。哨兵串与后端 api.rs 的
 *  Err 哨兵对应（404 载荷 data.error）：no_session=活/档双未命中（归档记录可能
 *  已被移除/清空，引导刷新）；no_resume_command=工具未入命令表（复用 resume-gate
 *  门的文案）；no_cwd=主机侧原目录不可用（同样禁用入口，不给假路径）；其余透传
 *  后端原文。文案走 mobile.archive.* 双语键（M5；reason 段含后端/resume-gate 原文） */
function resumeFailureCopy(error: string | null | undefined): string {
  if (error === "host_changed") return i18n.t("mobile.workspace.hostIdentityPending");
  if (error === "no_session") return i18n.t("mobile.archive.gone");
  if (error === "no_resume_command")
    return i18n.t("mobile.archive.resumeFailed", { reason: resumeUnsupportedReason() });
  if (error === "no_cwd")
    return i18n.t("mobile.archive.resumeFailed", { reason: i18n.t("mobile.resume.noProjectDir") });
  return i18n.t("mobile.archive.resumeFailed", {
    reason: error ?? i18n.t("mobile.archive.unknownError"),
  });
}

/** 恢复动作阶段（真实回执驱动；未知结果与失败都保留可再次核对入口） */
type ResumePhase =
  | { kind: "idle" }
  | { kind: "requesting" }
  | { kind: "accepted"; trustPromptExpected: boolean }
  | { kind: "failed"; message: string }
  | { kind: "unknown"; message: string };

/** 归档详情页（spec §7.3/§10.3）：只读消息（/session-messages 按 id 直读文件，零后端
 *  改动）+ 恢复动作「在主机恢复原会话」（复用 sessionOpen，只带原会话身份，不发首句）
 *  + 次要动作「从归档移除」。软归档活会话只提供「移回看板」。
 *  交互对齐活会话（2026-09-20 体验批）：独立滚动容器 + 进入落底 + 到顶/到底浮动钮
 *  + 总结模式折叠（归档恒为死会话：过程消息默认折叠、只直显最后 assistant 总结）
 *  + 底部动作区。 */
export default function ArchiveDetail({
  session,
  onBack,
  onArchiveChanged,
  embedded = false,
  active = true,
  hostName = null,
  hostId = null,
}: {
  session: ArchivedSession;
  onBack: () => void;
  /** 移除/移回成功后通知外层列表重拉（不改变当前历史范围与筛选）。
   *  F05 修复轮 2：携带归档操作开始时的 pairingEpoch；外层过期不再发起 load。 */
  onArchiveChanged?: (epoch: number) => void;
  /** true = 嵌入历史工作区栏位（高度由外层约束）；false = 独立整页 */
  embedded?: boolean;
  /** false = 详情被列表暂时隐藏：保留挂载并记住消息区阅读位置 */
  active?: boolean;
  /** 已配对主机名（操作说明用；null = 未取到，显示中性文案） */
  hostName?: string | null;
  /** 恢复写请求绑定的持久主机身份。 */
  hostId?: string | null;
}) {
  const [messages, setMessages] = useState<SessionMessage[] | null>(null);
  const [truncated, setTruncated] = useState(false);
  // 加载更早消息（体验批二，活会话同款）：limit 翻倍整页重拉（200→400→…→1000）
  const [limit, setLimit] = useState(ARCHIVE_PAGE_LIMIT);
  const [contentError, setContentError] = useState(false);
  const [archiveReason, setArchiveReason] = useState<
    "no_transcript" | "no_completed_steps" | "expired"
  >();
  const [resume, setResume] = useState<ResumePhase>({ kind: "idle" });
  // 主机回执发现的不可恢复原因（no_cwd/no_resume_command）：与前端预检同口径
  // 禁用入口，避免继续给假路径
  const [hostBlockedReason, setHostBlockedReason] = useState<string | null>(null);
  const [confirmRemove, setConfirmRemove] = useState(false);
  // I6 + T01：冻结「用户看到并确认的那条记录」的完整身份（host + epoch + 工具 +
  // 目录 + 版本 lastSeenAt）。agent_type / last_seen 都可被桌面注册路径原地 UPDATE
  // 改变——只带 session_id（或漏版本）的删除会在「确认后、删除前」被另一工具或
  // 同工具换版本的行替换时误删新行。
  const removeOwnerRef = useRef<{
    hostId: string;
    epoch: number;
    agentType: string;
    instanceId?: string;
    projectPath: string;
    lastSeenAt: string;
  } | null>(null);
  // 移除失败行内反馈（终审 Finding 3：Promise 拒绝无 .catch → 按钮无反应 +
  // unhandled rejection）；不复用 contentError/resume 状态（语义不同），下次点击清除。
  // "gone" = 后端 deleted: 0（用户确认的版本已不在）：不得假装删除成功返回列表。
  const [removeFailure, setRemoveFailure] = useState<"error" | "gone" | null>(null);
  // T01：没有可确认的版本（协议缺字段）时不允许删除——不省略参数赌后端，直接禁用入口。
  const removeVersionMissing = typeof session.lastSeenAt !== "string" || !session.lastSeenAt.trim();
  // 移回看板失败行内反馈（软归档活会话的动作）；下次点击清除
  const [unhideError, setUnhideError] = useState(false);
  // 折叠覆盖表：稳定消息键 → 强制折叠/展开（活会话同款语义；「收起」= 清空回
  // 默认折叠态）。**不用 seq 当键**：分页重拉会整体重排 seq，同一消息换页后
  // 拿到新 seq，覆盖表与翻页锚点都会错位到别的消息。
  const [expandedOverride, setExpandedOverride] = useState<Map<string, boolean>>(new Map());
  // 浮动钮显隐（onScroll 驱动；阈值与活会话「跳到最新」同源）
  const [showJumpTop, setShowJumpTop] = useState(false);
  const [showJumpBottom, setShowJumpBottom] = useState(false);
  const areaRef = useRef<HTMLDivElement>(null);
  // 加载更早消息的滚动锚：重拉后把视图锚回原顶部消息（不把用户甩到底部）。
  // 存稳定键而非 seq：limit 翻倍重编号后 seq 指向的是另一条消息。
  const anchorKeyRef = useRef<string | null>(null);
  // 归档内阅读位置：窄屏返回列表时详情只隐藏不卸载，重新打开同一条时还原消息区滚动
  const areaScrollTopRef = useRef<number | null>(null);
  const wasActiveRef = useRef(active);
  // 相对时长基准时钟（react-hooks/purity 禁渲染期调 Date.now，同 Board 惯例）：
  // 挂载时取一次快照（归档详情为静态只读页，无需定时走动）
  const [now] = useState(() => Date.now());
  const antigravity = session.agentType === "antigravity";
  const canResume = !antigravity && session.form === "cli";
  const restoreAttempt = useRef<string | null>(null);
  const [legacyPending, setLegacyPending] = useState(false);
  const checking = useRef<AbortController | null>(null);
  useEffect(() => () => checking.current?.abort(), []);

  const reason = hostBlockedReason ?? resumeUnavailableReason(session);
  const resumeInFlight = resume.kind === "requesting" || resume.kind === "accepted";
  const resumeLabel =
    resume.kind === "requesting"
      ? i18n.t("mobile.archive.resumeRequesting")
      : resume.kind === "accepted"
        ? i18n.t("mobile.archive.resumeSent")
        : i18n.t("mobile.archive.resume");
  const resumeStatus =
    resume.kind === "requesting"
      ? i18n.t("mobile.archive.resumeRequestingStatus")
      : resume.kind === "accepted"
        ? i18n.t("mobile.archive.resumeAccepted")
        : resume.kind === "failed" || resume.kind === "unknown"
          ? resume.message
          : null;
  // 最后状态显示名（spec §7.3 顶部信息行要求）：lastStatus 小写串与 statusLabel
  // 六键（waiting/processing/thinking/compacting/idle/finished）精确对齐——Rust 端
  // format!("{:?}", status).to_lowercase() 产物一致；未知串回退原文（M5 Task 7：
  // 经 board-logic.statusLabel 渲染期现取 i18n，中英随语言切换）
  const lastStatusLabel = statusLabel(session.lastStatus);

  // 归档与活会话共用阅读字号：只读页也按同一偏好缩放正文/代码/工具参数。
  const remotePreferences = useSyncExternalStore(
    subscribeRemotePreferences,
    currentRemotePreferences,
    currentRemotePreferences
  );
  const fontScale = remotePreferences.fontScale;
  // 正文渲染与活会话同源（Markdown / 代码块 / 工具参数 / 计划卡）；只读模式把
  // 文件与文档目标降级为可见文本——归档没有授权预览端点，不冒充可点链接。
  const openArchiveFile = useCallback(() => undefined, []);
  const { renderBody: renderStandardBody } = useMessageRenderers({
    openFile: openArchiveFile,
    files: EMPTY_FILES,
    // 相对文档链接以归档记录的会话目录为基准解析（只读展示仍保留完整候选路径，
    // 供 T09 授权宿主预览接线时复用同一地址表示；不读取文件）。
    projectPath: session.projectPath,
    readOnly: true,
  });

  // 原始记录只展示文本，正文中的链接也不生成外跳或文件入口。
  const renderBody = (message: SessionMessage) =>
    antigravity ? (
      <div className="[overflow-wrap:anywhere] whitespace-pre-wrap">{message.content}</div>
    ) : (
      renderStandardBody(message)
    );
  const archive = antigravity ? session : undefined;
  const archiveVisible = !antigravity || active;
  useLayoutEffect(() => {
    setArchiveReason(undefined);
    setMessages(null);
    setContentError(false);
    setTruncated(false);
    setExpandedOverride(new Map());
  }, [hostId, session.sessionId, session.agentType, session.instanceId, archive, archiveVisible]);

  useEffect(() => {
    let alive = true;
    const epoch = currentPairingEpoch();
    if (!archiveVisible || !hostId || !hostId.trim()) return;
    const controller = new AbortController();
    fetchSessionMessages(session.agentType, session.sessionId, limit, {
      expectedHostId: hostId,
      instanceId: session.instanceId,
      history: true,
      archive,
      signal: controller.signal,
    })
      .then((p) => {
        if (!alive || !isPairingEpochCurrent(epoch)) return;
        const reason = p.antigravity?.reason;
        setArchiveReason(
          reason === "no_transcript" || reason === "no_completed_steps" ? reason : undefined
        );
        setMessages(p.messages);
        setTruncated(p.truncated);
      })
      .catch((error) => {
        if (!alive || !isPairingEpochCurrent(epoch)) return;
        if (archive) {
          setMessages(null);
          setTruncated(false);
          if (error instanceof ApiError && [403, 409].includes(error.status ?? 0)) {
            setArchiveReason("expired");
            return;
          }
        }
        setContentError(true);
      });
    return () => {
      alive = false;
      controller.abort();
    };
  }, [
    session.agentType,
    session.sessionId,
    session.instanceId,
    limit,
    hostId,
    archive,
    archiveVisible,
  ]);

  // 消息稳定身份（C09/UI-4）：seq 每页重编号，不能当身份；键 = 内容指纹 +
  // 从尾部数的同指纹序号（见 message-fold.stableMessageKeys）。
  const messageKeys = useMemo(
    () => (messages === null ? [] : stableMessageKeys(messages)),
    [messages]
  );

  // 加载更早消息（活会话同款）：limit 翻倍整页重拉，锚定原顶部消息不甩屏
  const hasLoadMore =
    messages !== null &&
    !contentError &&
    (messages.length >= limit || truncated) &&
    limit < MAX_LIMIT;

  const loadMore = useCallback(() => {
    // 锚 = 当前窗口第一条的稳定键；新页（更大 limit）里它仍是同一条内容。
    anchorKeyRef.current = messageKeys[0] ?? null;
    setLimit((l) => Math.min(l * 2, MAX_LIMIT));
  }, [messageKeys]);

  // 折叠判定（C09/UI-4 共用逐工具规则）：只有明确的过程类别可折叠。助手正文
  // （含更早回合的最终答复与无法归属的正文）一律直显——不再用「最后一条
  // assistant」猜回合终稿，归档打开时不会把实际答复藏起来。
  const isToggleable = useCallback((m: SessionMessage) => isProcessFoldable(m), []);

  const isCollapsed = useCallback(
    (key: string, m: SessionMessage) => {
      const forced = expandedOverride.get(key);
      return forced !== undefined ? forced : isToggleable(m);
    },
    [expandedOverride, isToggleable]
  );

  const toggleCollapsed = useCallback(
    (key: string, m: SessionMessage) => {
      setExpandedOverride((prev) => {
        const next = new Map(prev);
        next.set(key, !isCollapsed(key, m));
        return next;
      });
    },
    [isCollapsed]
  );

  const toggleableEntries = useMemo(
    () =>
      messages === null
        ? []
        : messages
            .map((message, index) => ({ message, key: messageKeys[index] ?? `seq-${message.seq}` }))
            .filter(({ message }) => isToggleable(message)),
    [messages, messageKeys, isToggleable]
  );
  const collapsedCount = toggleableEntries.filter(({ key, message }) =>
    isCollapsed(key, message)
  ).length;
  const allCollapsed = toggleableEntries.length > 0 && collapsedCount === toggleableEntries.length;

  const expandAll = useCallback(() => {
    setExpandedOverride((prev) => {
      const next = new Map(prev);
      // 覆盖表值语义 = 强制折叠与否（false = 强制展开，见 isCollapsed）
      for (const { key } of toggleableEntries) next.set(key, false);
      return next;
    });
  }, [toggleableEntries]);

  const collapseAll = useCallback(() => setExpandedOverride(new Map()), []);

  // 浮动钮显隐（onScroll 驱动；活会话同款阈值——贴底/贴顶阅读时是纯噪声）
  const handleAreaScroll = useCallback(() => {
    const el = areaRef.current;
    if (!el) return;
    areaScrollTopRef.current = el.scrollTop;
    setShowJumpTop(el.scrollTop > JUMP_SHOW_THRESHOLD_PX);
    setShowJumpBottom(el.scrollHeight - el.scrollTop - el.clientHeight > JUMP_SHOW_THRESHOLD_PX);
  }, []);

  const jumpToTop = useCallback(() => {
    const el = areaRef.current;
    if (!el) return;
    el.scrollTop = 0;
    setShowJumpTop(false);
  }, []);

  const jumpToBottom = useCallback(() => {
    const el = areaRef.current;
    if (!el) return;
    el.scrollTop = el.scrollHeight;
    setShowJumpBottom(false);
  }, []);

  // 从列表返回后重新显示同一条归档：还原隐藏前的消息区阅读位置（首次挂载不介入，
  // 由下方「首次进入落底」负责）
  useLayoutEffect(() => {
    if (!active) {
      wasActiveRef.current = false;
      return;
    }
    if (wasActiveRef.current) return;
    wasActiveRef.current = true;
    const el = areaRef.current;
    if (el !== null && areaScrollTopRef.current !== null) {
      el.scrollTop = areaScrollTopRef.current;
    }
  }, [active]);

  // 滚动定位：有锚（加载更早后）锚回原顶部消息；无锚（首次进入）落底
  useEffect(() => {
    const el = areaRef.current;
    if (messages === null || el === null) return;
    if (anchorKeyRef.current !== null) {
      const anchorKey = anchorKeyRef.current;
      const target = el.querySelector<HTMLElement>(
        `[data-msg-key="${anchorKey.replace(/["\\]/g, "\\$&")}"]`
      );
      anchorKeyRef.current = null;
      if (target) {
        target.scrollIntoView({ block: "start" });
        return;
      }
    }
    el.scrollTop = el.scrollHeight;
  }, [messages]);

  const pendingRestore = resume.kind === "unknown" && session.agentType === "opencode";
  const checkRestore = async (attempt: string, epochAtStart: number) => {
    checking.current?.abort();
    const controller = new AbortController();
    checking.current = controller;
    const timeout = setTimeout(() => controller.abort(), 5000);
    try {
      const status = await fetchSessionOpenStatus(session.sessionId, attempt, controller.signal);
      if (!isPairingEpochCurrent(epochAtStart) || restoreAttempt.current !== attempt) return;
      if (
        status.status === "confirmed" &&
        status.restoreAttemptId === attempt &&
        status.windowIdentity
      ) {
        restoreAttempt.current = null;
        setResume({ kind: "accepted", trustPromptExpected: false });
        return;
      }
    } catch {
      // 查证失败不改变原请求归属。
    } finally {
      clearTimeout(timeout);
    }
    if (isPairingEpochCurrent(epochAtStart))
      setResume({ kind: "unknown", message: i18n.t("mobile.archive.restorePendingHint") });
  };
  const abandonRestore = async () => {
    if (!hostId || !legacyPending) return;
    const epoch = currentPairingEpoch();
    checking.current?.abort();
    setResume({ kind: "requesting" });
    try {
      const r = await sessionOpen(session.sessionId, {
        agentType: session.agentType,
        expectedHostId: hostId,
        abandon: true,
      });
      if (!isPairingEpochCurrent(epoch)) return;
      if (r.status === "opening") {
        setLegacyPending(false);
        restoreAttempt.current = null;
        setResume({ kind: "accepted", trustPromptExpected: r.trustPromptExpected === true });
        return;
      }
      if (r.status === "abandoned") {
        setLegacyPending(false);
        restoreAttempt.current = null;
        setResume({ kind: "idle" });
        return;
      }
    } catch {
      /* 不确定时仍留在核对状态 */
    }
    if (isPairingEpochCurrent(epoch))
      setResume({ kind: "unknown", message: i18n.t("mobile.archive.restorePendingHint") });
  };
  const handleOpen = async () => {
    if (!canResume || !hostId || reason !== null || resumeInFlight) return;
    const epochAtStart = currentPairingEpoch();
    setResume({ kind: "requesting" });
    if (restoreAttempt.current) return checkRestore(restoreAttempt.current, epochAtStart);
    const attempt =
      session.agentType === "opencode" && !legacyPending ? newOpenCodeCreateRequestId() : undefined;
    restoreAttempt.current = attempt ?? null;
    try {
      // 既有 sessionOpen 契约：只带原会话身份（主机按会话查找登记行里的工具/目录），
      // 不携带首句/正文/新建字段。不乐观跳看板——回执只决定状态展示。
      const r = await sessionOpen(session.sessionId, {
        restoreAttemptId: attempt,
        expectedHostId: hostId,
        agentType: session.agentType,
        instanceId: session.instanceId,
      });
      if (!isPairingEpochCurrent(epochAtStart)) return;
      if (
        r.status === "pending" ||
        (attempt &&
          r.status === "opening" &&
          r.restoreAttemptId !== undefined &&
          (!r.windowIdentity || r.restoreAttemptId !== attempt))
      ) {
        if (attempt && r.restoreAttemptId === attempt) return checkRestore(attempt, epochAtStart);
        // 旧恢复通道不登记 Windows 尝试号，仅允许原端点核对或显式放弃。
        if (r.restoreAttemptId === undefined) {
          restoreAttempt.current = null;
          setLegacyPending(true);
        }
        setResume({ kind: "unknown", message: i18n.t("mobile.archive.restorePendingHint") });
        return;
      }
      setLegacyPending(false);
      restoreAttempt.current = null;
      if (r.status === "abandoned") {
        setResume({ kind: "idle" });
        return;
      }
      if (r.status === "opening") {
        // T3 未信任预检：主机将弹终端信任提示，手机注入答不了。状态条如实显示
        // 「去主机终端应答」，会话不自动上板也不伪造成功。
        setResume({
          kind: "accepted",
          trustPromptExpected: r.trustPromptExpected === true,
        });
        return;
      }
      setResume({ kind: "failed", message: resumeFailureCopy(r.error) });
    } catch (e) {
      if (!isPairingEpochCurrent(epochAtStart)) return;
      // 404 哨兵在响应体 data.error（api.ts 解析进 ApiError.data）——可定位的结构性
      // 失败（目录不可用/工具无恢复命令）同时禁用入口；无错误码（网络等）归「结果未知」，
      // 不宣称已开始打开。
      const code = e instanceof ApiError ? (e.data?.error as string | undefined) : undefined;
      // 主机明确拒绝且未登记本次尝试时，不查询一个不存在的窗口收据。
      // 网络异常和 5xx 仍须保留原尝试号，避免另开一个窗口。
      if (
        e instanceof ApiError &&
        (e.status === 400 ||
          e.status === 404 ||
          (e.status === 409 && code === "OC_RESTORE_PENDING"))
      )
        restoreAttempt.current = null;
      if (code === "no_cwd") {
        setHostBlockedReason(i18n.t("mobile.resume.noProjectDir"));
        setResume({ kind: "failed", message: resumeFailureCopy(code) });
        return;
      }
      if (code === "no_resume_command") {
        setHostBlockedReason(resumeUnsupportedReason());
        setResume({ kind: "failed", message: resumeFailureCopy(code) });
        return;
      }
      if (code !== undefined) {
        setResume({ kind: "failed", message: resumeFailureCopy(code) });
        return;
      }
      setResume({
        kind: "unknown",
        message: i18n.t("mobile.archive.resumeUnknown", { reason: String(e) }),
      });
    }
  };

  return (
    <div
      className={
        embedded
          ? "mx-auto flex h-full min-h-0 w-full max-w-3xl flex-col px-4 text-[var(--tx)]"
          : "mx-auto flex h-dvh max-w-3xl flex-col px-4 text-[var(--tx)]"
      }
    >
      <header className="flex shrink-0 items-center gap-2 pt-4">
        <button
          type="button"
          onClick={onBack}
          className="text-sm text-[var(--mut)]"
          aria-label={i18n.t("mobile.archive.backToListAria")}
        >
          {i18n.t("mobile.archive.back")}
        </button>
        <h1 className="min-w-0 truncate text-lg font-semibold">
          {antigravity && session.title ? session.title : session.projectName}
        </h1>
      </header>
      <p className="mt-1 shrink-0 text-xs [overflow-wrap:anywhere] text-[var(--mut)]">
        {chipLabel(session.agentType, session.form)} · {session.projectPath} · {lastStatusLabel} ·{" "}
        {formatRelativeTime(session.lastSeenAt, now)}
        {i18n.language.startsWith("zh") ? "" : " · "}
        {i18n.t(session.hiddenAlive ? "mobile.archive.alive" : "mobile.archive.ended")}{" "}
        {session.hiddenAlive && (
          <span
            data-testid="hidden-alive-badge"
            className="rounded-full bg-green-100 px-1.5 py-0.5 text-[10px] text-green-700 dark:bg-green-900/40 dark:text-green-300"
          >
            {i18n.t("mobile.archive.aliveHidden")}
          </span>
        )}
      </p>

      {/* 窗口截断诚实提示（到顶 ≠ 全会话顶：更早内容未加载） */}
      {truncated && messages !== null && (
        <p
          data-testid="archive-truncated"
          className="mt-2 shrink-0 rounded-lg bg-amber-50 px-3 py-1.5 text-center text-xs text-amber-700 dark:bg-amber-950/40 dark:text-amber-400"
        >
          {i18n.t("mobile.archive.truncated", {
            count: antigravity ? messages.length : ARCHIVE_PAGE_LIMIT,
          })}
        </p>
      )}

      {/* 折叠提示行（活会话 Bug 8 同款）：有可折叠内容即出现（不看当前折叠数——
          全部展开后「收起」仍要可达），计数如实显示 */}
      {toggleableEntries.length > 0 && (
        <div
          data-testid="archive-fold-banner"
          className="mt-2 flex shrink-0 items-center justify-between rounded-lg bg-[var(--cbg)] px-3 py-1.5 text-xs text-[var(--mut)]"
        >
          <span>{i18n.t("mobile.archive.foldedCount", { count: collapsedCount })}</span>
          <button
            type="button"
            data-testid="archive-process-toggle"
            aria-label={i18n.t(
              allCollapsed ? "mobile.archive.expandAll" : "mobile.archive.collapse"
            )}
            title={i18n.t(allCollapsed ? "mobile.archive.expandAll" : "mobile.archive.collapse")}
            onClick={allCollapsed ? expandAll : collapseAll}
            className="fold-focus inline-flex shrink-0 items-center gap-1 underline"
          >
            {allCollapsed ? <UnfoldVertical size={14} /> : <FoldVertical size={14} />}
          </button>
        </div>
      )}

      {/* 消息滚动区（活会话 MessageScrollArea 同款形态）：wrapper 持 relative，
          浮动按钮放 wrapper 才不随内容滚走。data-font-scale 与活会话同一阅读
          作用域：正文/代码/工具参数随远程设置字号缩放。 */}
      <div className="relative mt-2 min-h-0 flex-1">
        <div
          ref={areaRef}
          data-testid="message-area"
          data-font-scale={fontScale}
          className="h-full overflow-y-auto pr-1"
          onScroll={handleAreaScroll}
        >
          {contentError && (
            <p className="py-6 text-center text-sm text-[var(--mut)]">
              {i18n.t("mobile.archive.contentUnreadable")}
            </p>
          )}
          {antigravity && (
            <p
              data-testid="archive-readonly"
              className="mb-3 border-y border-[var(--stroke-subtle)] py-2 text-xs leading-relaxed text-[var(--mut)]"
            >
              {i18n.t("mobile.antigravity.archive")}
            </p>
          )}
          {archiveReason && (
            <p className="py-5 text-center text-sm text-[var(--mut)]">
              {i18n.t(`mobile.antigravity.${archiveReason}`)}
            </p>
          )}
          {!archiveReason && messages === null && !contentError && (
            <p className="py-6 text-center text-sm text-[var(--mut)]">
              {i18n.t("mobile.detail.loading")}
            </p>
          )}
          {!archiveReason && messages?.length === 0 && (
            <p className="py-6 text-center text-sm text-[var(--mut)]">
              {i18n.t("mobile.archive.noMessages")}
            </p>
          )}
          {/* 加载更早消息（体验批二，活会话同款）：条数达 limit 或 truncated 即提供 */}
          {hasLoadMore && (
            <button
              type="button"
              data-testid="load-more"
              onClick={loadMore}
              className="mx-auto mb-2 block rounded-lg border border-[var(--cb)] px-3 py-1.5 text-xs text-[var(--mut)] hover:bg-[var(--cbg)] dark:hover:bg-[var(--btnp)]"
            >
              {i18n.t("mobile.detail.loadMore")}
            </button>
          )}
          <ul className="flex flex-col gap-2 pb-2">
            {messages?.map((m, index) => {
              const key = messageKeys[index] ?? `seq-${m.seq}`;
              const toggleable = isToggleable(m);
              const collapsed = isCollapsed(key, m);
              const isUser = m.kind === "user";
              return (
                <li
                  key={key}
                  // data-testid 仍按当前页 seq 命名（阅读/取证便利）；**身份**一律是
                  // data-msg-key（分页重编号后锚点与展开态都认它）。
                  data-testid={`msg-${m.seq}`}
                  data-msg-key={key}
                  data-kind={m.kind}
                  className={
                    isUser
                      ? "relative flex flex-col items-end"
                      : "relative flex flex-col items-start"
                  }
                >
                  {antigravity && (
                    <small className="text-[var(--mut)]">
                      {i18n.t(
                        m.kind === "tool-call"
                          ? "mobile.antigravity.tool"
                          : isUser
                            ? "mobile.antigravity.user"
                            : "mobile.antigravity.assistant"
                      )}{" "}
                      {m.ts != null && new Date(m.ts).toLocaleString()}
                    </small>
                  )}
                  {toggleable ? (
                    // A4（方案 A 极简文档风）：过程折叠只有透明单层行，无外框；
                    // 展开正文以左侧细竖线表示从属关系。
                    <div data-testid={`archive-fold-entry-${m.seq}`} className="w-full">
                      <button
                        type="button"
                        data-testid={`msg-${m.seq}-toggle`}
                        aria-expanded={!collapsed}
                        onClick={() => toggleCollapsed(key, m)}
                        className="fold-row-minimal"
                      >
                        {collapsed ? <ChevronRight size={13} /> : <ChevronDown size={13} />}
                        <span className="truncate">{collapsedLabel(m)}</span>
                      </button>
                      {!collapsed && (
                        <div className="fold-body-minimal" data-msg-body={m.seq}>
                          {renderBody(m)}
                        </div>
                      )}
                    </div>
                  ) : isUser ? (
                    // 用户短消息：独立浅中性底色；助手/计划/未知正文平铺（透明、无描边）。
                    <>
                      <div className="max-w-[85%] rounded-2xl bg-[var(--user-bubble-bg)] px-3 py-2 text-[length:var(--read-body,14px)] text-[var(--tx)]">
                        {renderBody(m)}
                      </div>
                      {m.content !== "" && (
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
                    </>
                  ) : (
                    <div className="w-full px-0 py-0 text-[length:var(--read-body,14px)] text-[var(--tx)]">
                      {renderBody(m)}
                    </div>
                  )}
                </li>
              );
            })}
          </ul>
        </div>
        {showJumpTop && (
          <button
            type="button"
            data-testid="jump-to-top"
            aria-label={i18n.t("mobile.detail.jumpTop")}
            title={i18n.t("mobile.detail.jumpTop")}
            onClick={jumpToTop}
            className="absolute top-2 right-2 z-10 rounded-full border border-[var(--cb)] bg-[var(--cbg)] p-2 text-[var(--mut)] shadow-md hover:bg-[var(--cbg)] dark:hover:bg-[var(--btnp)]"
          >
            <ArrowUpToLine size={16} />
          </button>
        )}
        {showJumpBottom && (
          <button
            type="button"
            data-testid="jump-to-bottom"
            aria-label={i18n.t("mobile.archive.jumpBottom")}
            title={i18n.t("mobile.archive.jumpBottom")}
            onClick={jumpToBottom}
            className="absolute right-2 bottom-2 z-10 rounded-full border border-[var(--cb)] bg-[var(--cbg)] p-2 text-[var(--mut)] shadow-md hover:bg-[var(--cbg)] dark:hover:bg-[var(--btnp)]"
          >
            <ArrowDownToLine size={16} />
          </button>
        )}
      </div>

      {/* 底部动作区：软归档活会话=「移回看板」（只恢复既有会话可见性）；真死归档=
          「在主机恢复原会话」（主，上）+「移除」（次，下）。恢复动作附近如实展示
          主机、工具、原目录和「不会发送首句」。 */}
      <div className="shrink-0 px-1 pt-3">
        {!antigravity && session.hiddenAlive ? (
          <>
            <p
              data-testid="unhide-hint"
              className="mb-2 rounded-lg bg-[var(--cbg)] px-2.5 py-2 text-xs text-[var(--mut)]"
            >
              {i18n.t("mobile.archive.unhideHint")}
            </p>
            <button
              type="button"
              data-testid="unhide-session"
              onClick={() => {
                setUnhideError(false);
                const epochAtStart = currentPairingEpoch();
                unhideSession(session.sessionId, {
                  expectedHostId: hostId ?? "",
                  agentType: session.agentType,
                  instanceId: session.instanceId,
                })
                  .then(() => {
                    if (!isPairingEpochCurrent(epochAtStart)) return;
                    onArchiveChanged?.(epochAtStart);
                    onBack();
                  })
                  .catch(() => {
                    if (isPairingEpochCurrent(epochAtStart)) setUnhideError(true);
                  });
              }}
              className="w-full rounded-lg bg-[var(--btnp)] px-3 py-2 text-sm text-[var(--btnpt)]"
            >
              {i18n.t("mobile.archive.unhide")}
            </button>
            {unhideError && (
              <p className="mt-1 text-center text-xs text-red-600">
                {i18n.t("mobile.archive.manageError")}
              </p>
            )}
          </>
        ) : canResume ? (
          <>
            <div
              data-testid="resume-target"
              className="mb-2 rounded-lg bg-[var(--cbg)] px-2.5 py-2 text-xs text-[var(--mut)]"
            >
              <p>
                {i18n.t("mobile.archive.resumeTarget", {
                  host: hostName?.trim() || i18n.t("mobile.archive.hostUnknown"),
                  tool: chipLabel(session.agentType),
                })}
              </p>
              <p data-testid="resume-project-path" className="break-all">
                {i18n.t("mobile.archive.resumeProjectPath", {
                  path: session.projectPath?.trim() || i18n.t("mobile.archive.noProjectPath"),
                })}
              </p>
              <p data-testid="resume-no-first-message">
                {i18n.t("mobile.archive.resumeNoFirstMessage")}
              </p>
            </div>
            <button
              type="button"
              data-testid="session-open"
              disabled={reason !== null || resumeInFlight}
              title={reason ?? undefined}
              onClick={() => void handleOpen()}
              className="w-full rounded-lg bg-green-700 px-3 py-2 text-sm text-white enabled:hover:bg-green-800 disabled:opacity-50"
            >
              {pendingRestore ? i18n.t("mobile.archive.restorePending") : resumeLabel}
            </button>
            {pendingRestore && legacyPending && (
              <button
                data-testid="session-abandon"
                type="button"
                className="mt-2 text-sm underline"
                onClick={() => void abandonRestore()}
              >
                {i18n.t("mobile.archive.restoreAbandon")}
              </button>
            )}
            {reason && (
              <p
                data-testid="resume-blocked-reason"
                className="mt-1 text-center text-xs text-[var(--mut)]"
              >
                {reason}
              </p>
            )}
            {resumeStatus !== null && (
              <p
                data-testid={pendingRestore ? "session-open-pending-hint" : "resume-status"}
                role="status"
                aria-live="polite"
                className={`mt-1 text-center text-xs ${
                  resume.kind === "failed"
                    ? "text-red-600"
                    : resume.kind === "unknown"
                      ? "text-amber-600"
                      : "text-[var(--mut)]"
                }`}
              >
                {resumeStatus}
              </p>
            )}
            {resume.kind === "accepted" && resume.trustPromptExpected && (
              <p
                data-testid="resume-trust-prompt"
                className="mt-1 rounded-lg bg-amber-50 px-2 py-1 text-center text-xs text-amber-700 dark:bg-amber-950/40 dark:text-amber-400"
              >
                {i18n.t("mobile.archive.resumeTrustPrompt")}
              </p>
            )}
          </>
        ) : antigravity ? null : (
          <p data-testid="archive-readonly" className="text-sm text-[var(--mut)]">
            {i18n.t("mobile.archive.readOnly")}
          </p>
        )}
      </div>

      {!antigravity && !session.hiddenAlive && (
        <div className="shrink-0 pt-2 pb-6">
          {confirmRemove ? (
            <span className="flex gap-2">
              <button
                type="button"
                data-testid="archive-remove-confirm"
                className="flex-1 rounded-lg border border-red-300 px-3 py-1.5 text-xs text-red-600"
                onClick={() => {
                  setRemoveFailure(null);
                  const owner = removeOwnerRef.current;
                  if (!owner || !isPairingEpochCurrent(owner.epoch) || owner.hostId !== hostId)
                    return;
                  // T01：冻结的版本缺失（协议缺字段）→ 零请求，如实提示（不赌后端）
                  if (owner.lastSeenAt.trim() === "") {
                    setRemoveFailure("gone");
                    return;
                  }
                  const epochAtStart = owner.epoch;
                  deleteArchivedSession(session.sessionId, {
                    expectedHostId: owner.hostId,
                    instanceId: owner.instanceId,
                    agentType: owner.agentType,
                    projectPath: owner.projectPath,
                    lastSeenAt: owner.lastSeenAt,
                  })
                    .then((deleted) => {
                      if (!isPairingEpochCurrent(epochAtStart)) return;
                      // T01：deleted: 0 = 用户确认的版本已不在（被替换/移除）——
                      // 不得假装删除成功返回列表，如实提示并留在详情页。
                      if (typeof deleted !== "number" || deleted < 1) {
                        setRemoveFailure("gone");
                        return;
                      }
                      onArchiveChanged?.(epochAtStart);
                      onBack();
                    })
                    .catch(() => {
                      if (isPairingEpochCurrent(epochAtStart)) setRemoveFailure("error");
                    });
                }}
              >
                {i18n.t("mobile.archive.removeConfirm")}
              </button>
              <button
                type="button"
                className="flex-1 rounded-lg border border-[var(--cb)] px-3 py-1.5 text-xs"
                onClick={() => setConfirmRemove(false)}
              >
                {i18n.t("mobile.archive.cancel")}
              </button>
            </span>
          ) : (
            <button
              type="button"
              data-testid="archive-remove"
              disabled={removeVersionMissing}
              title={removeVersionMissing ? i18n.t("mobile.archive.gone") : undefined}
              className="w-full rounded-lg border border-red-300 px-3 py-2 text-sm text-red-600 hover:bg-red-50 disabled:opacity-50 dark:border-red-900 dark:hover:bg-red-950/40"
              onClick={() => {
                setRemoveFailure(null);
                removeOwnerRef.current = {
                  hostId: hostId ?? "",
                  epoch: currentPairingEpoch(),
                  agentType: session.agentType,
                  instanceId: session.instanceId,
                  projectPath: session.projectPath,
                  // 原文透传：不做格式转换/trim，后端按同一文本比对版本
                  lastSeenAt: typeof session.lastSeenAt === "string" ? session.lastSeenAt : "",
                };
                setConfirmRemove(true);
              }}
            >
              {i18n.t("mobile.archive.remove")}
            </button>
          )}
          {removeFailure !== null && (
            <p data-testid="archive-remove-error" className="mt-1 text-center text-xs text-red-600">
              {i18n.t(
                removeFailure === "gone" ? "mobile.archive.gone" : "mobile.archive.manageError"
              )}
            </p>
          )}
          {removeVersionMissing && (
            <p
              data-testid="archive-remove-version-missing"
              className="mt-1 text-center text-xs text-[var(--mut)]"
            >
              {i18n.t("mobile.archive.gone")}
            </p>
          )}
        </div>
      )}
    </div>
  );
}
