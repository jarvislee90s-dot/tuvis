import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import i18n from "@/i18n";
import {
  deleteArchivedSession,
  fetchArchivedSessions,
  fetchHost,
  type ArchivedPayload,
  type ArchivedSession,
} from "./api";
import { chipLabel, filterArchivedByProject, filterArchivedByTool } from "./archive-logic";
// 复用既有导出（勿自造）：formatRelativeTime 相对时间
import { formatRelativeTime } from "./board-logic";
import { currentPairingEpoch, isPairingEpochCurrent } from "./pairing-epoch";
import ArchiveDetail from "./ArchiveDetail";
import type { WidthTier } from "./workspace-layout";

/** I6：批量清空的显式作用域令牌（后端 `agent_type` 必填；`all` 表示「全部工具归档」）。 */
const ARCHIVE_SCOPE_ALL = "all";

type Days = 1 | 3 | 7;

/** 空态文案：无筛选时按当前天数给扩窗引导（7 天已到顶 → 暂无）；有筛选残留
 * （常见：选定项目后切小窗，新窗口不含该项目）——扩窗文案会误导（扩了也没有），
 * 改显筛选语义（评审 Minor）。文案 M5 双语键现取 */
function emptyStateText(days: Days, tool: string, project: string): string {
  if (tool !== "all" || project !== "all") return i18n.t("mobile.archive.filterNoMatch");
  if (days === 7) return i18n.t("mobile.archive.empty");
  if (days === 3) return i18n.t("mobile.archive.empty3d");
  return i18n.t("mobile.archive.empty1d");
}

/** 历史会话页（spec §7.2）：懒加载（进页 days=1，切天数重拉，页内不轮询——
 *  死数据静态）；双维筛选（工具 chips × 项目下拉）独立于活板选择；卡片无按钮
 *  （裁决 6——打开动作只在详情页）。 */
export default function ArchiveBoard({
  onBack,
  onOpenCard,
  onUnpaired,
  embedded = false,
  refreshKey = 0,
  refreshEpoch,
  hostId = null,
}: {
  onBack: () => void;
  onOpenCard: (s: ArchivedSession) => void;
  /** 403（配对态在历史页内过期）→ 透传 App 置 paired=false 回配对页（Board 同款）。
   *  F05 修复轮 1：携带请求发起时的 pairingEpoch，App 只接受当前代际（迟到 403 作废）。 */
  onUnpaired: (epoch: number) => void;
  /** true = 作为历史工作区左栏嵌入（高度由外层滚动容器约束） */
  embedded?: boolean;
  /** 变更计数：详情里移除/移回成功后递增，触发列表重拉（范围与筛选不变） */
  refreshKey?: number;
  /** F05 修复轮 2：触发本次 refresh 的归档操作开始 epoch；过期则不发起 load */
  refreshEpoch?: number;
  hostId?: string | null;
}) {
  const [days, setDays] = useState<Days>(1);
  const [data, setData] = useState<ArchivedPayload | null>(null);
  const [error, setError] = useState(false);
  // 清空归档失败的行内反馈（终审 Finding 3：Promise 拒绝无 .catch → 按钮无反应 +
  // unhandled rejection）。不复用 error（那是加载失败语义，会带出 retry 按钮误导）；
  // 下次操作或刷新时清除
  const [manageError, setManageError] = useState(false);
  const [tool, setTool] = useState<string>("all");
  const [project, setProject] = useState<string>("all");
  // 相对时长基准时钟（react-hooks/purity 禁渲染期调 Date.now，同 Board 惯例）：
  // 挂载时取一次快照。历史页是死数据静态页（页内不轮询），时长冻结在进页时刻即可
  const [now] = useState(() => Date.now());
  const loadGeneration = useRef(0);
  useEffect(
    () => () => {
      loadGeneration.current += 1;
    },
    []
  );

  const load = useCallback(
    async (d: Days, epochAtRequest: number = currentPairingEpoch()) => {
      // F05 修复轮 2：归档操作开始时的 epoch 已过期 → 不发起后续读请求
      if (!isPairingEpochCurrent(epochAtRequest)) return;
      const generation = ++loadGeneration.current;
      setError(false);
      try {
        const p = await fetchArchivedSessions(d);
        // 旧配对迟到响应：不回写、不判废（B 可能已配对）
        if (!isPairingEpochCurrent(epochAtRequest)) return;
        if (generation !== loadGeneration.current) return;
        if (p === null) {
          // 403：配对态在本页过期 → 透传 App 回配对页（评审 Minor：原静默吞掉，
          // 用户停在历史页假活状态）
          onUnpaired(epochAtRequest);
          return;
        }
        if (!hostId || typeof p.hostId !== "string" || p.hostId !== hostId) {
          setData(null);
          setError(true);
          return;
        }
        setData(p);
      } catch {
        if (generation === loadGeneration.current && isPairingEpochCurrent(epochAtRequest))
          setError(true);
      }
    },
    [onUnpaired, hostId]
  );

  useEffect(() => {
    void load(days, refreshEpoch ?? currentPairingEpoch());
  }, [days, load, refreshKey, refreshEpoch]);

  const rows = data
    ? filterArchivedByProject(filterArchivedByTool(data.archived, tool), project)
    : [];
  // chips = 「全部」+ 当前窗口出现过的工具（动态——与活板 chips 的受管∩有卡不同，
  // 归档以结果集为准）
  const tools = ["all", ...new Set((data?.archived ?? []).map((s) => s.agentType))];

  return (
    <div className={embedded ? "h-full px-4" : "mx-auto max-w-3xl px-4"}>
      <header className="mb-3 flex items-center justify-between pt-4">
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={onBack}
            className="text-sm text-[var(--mut)]"
            aria-label={i18n.t("mobile.archive.backAria")}
          >
            {i18n.t("mobile.archive.back")}
          </button>
          <h1 className="text-lg font-semibold">{i18n.t("mobile.archive.title")}</h1>
        </div>
        <span className="flex items-center gap-2 text-xs text-[var(--mut)]">
          <button
            type="button"
            data-testid="archive-refresh"
            className="underline"
            onClick={() => {
              setManageError(false);
              void load(days);
            }}
          >
            {i18n.t("mobile.archive.refresh")}
          </button>
          <button
            type="button"
            data-testid="archive-clear"
            hidden={
              tool === "antigravity" ||
              (tool === "all" &&
                (!data ||
                  data.canClearAll === false ||
                  data.archived.some((row) => row.agentType === "antigravity")))
            }
            className="underline"
            onClick={() => {
              const epochAtStart = currentPairingEpoch();
              const expectedHostId = hostId ?? "";
              if (
                !window.confirm(
                  tool === "all"
                    ? i18n.t("mobile.archive.clearConfirm")
                    : i18n.t("mobile.archive.clearToolConfirm", { tool: chipLabel(tool) })
                )
              )
                return;
              if (!isPairingEpochCurrent(epochAtStart)) return;
              setManageError(false);
              // I6：批量清空必须带作用域声明（后端对缺字段一律 400 identity_required，
              // 旧客户端不再能只凭 session 目标清库）。按当前工具筛选决定范围，
              // 仅「全部」使用显式令牌 `all`。
              deleteArchivedSession(undefined, {
                expectedHostId,
                agentType: tool === "all" ? ARCHIVE_SCOPE_ALL : tool,
              })
                .then(() => {
                  if (!isPairingEpochCurrent(epochAtStart)) return;
                  void load(days, epochAtStart);
                })
                .catch(() => {
                  if (isPairingEpochCurrent(epochAtStart)) setManageError(true);
                });
            }}
          >
            {tool === "all"
              ? i18n.t("mobile.archive.clear")
              : i18n.t("mobile.archive.clearTool", { tool: chipLabel(tool) })}
          </button>
        </span>
      </header>

      {/* 清空归档失败反馈（终审 Finding 3）：小号红字贴近操作点，不触发 retry */}
      {manageError && (
        <p data-testid="archive-manage-error" className="mb-2 text-right text-xs text-red-600">
          {i18n.t("mobile.archive.manageError")}
        </p>
      )}

      {/* 第一行：工具 chips（文案复用 archive-logic.chipLabel → mobile.tool.* 键；选中态样式从简，品牌色后续按需） */}
      <div className="mb-2 flex gap-2 overflow-x-auto">
        {tools.map((t) => (
          <button
            key={t}
            type="button"
            onClick={() => setTool(t)}
            className={`rounded-full px-3 py-1 text-xs ${t === tool ? "bg-[var(--btnp)] text-[var(--btnpt)]" : "bg-[var(--cb)] text-[var(--tx)]"}`}
          >
            {chipLabel(t)}
          </button>
        ))}
      </div>

      {/* 第二行：项目下拉 + 天数分段 */}
      <div className="mb-3 flex gap-2">
        <select
          value={project}
          onChange={(e) => setProject(e.target.value)}
          className="min-w-0 flex-1 rounded-lg border border-[var(--cb)] px-2 py-1.5 text-sm"
          aria-label={i18n.t("mobile.archive.projectFilterAria")}
        >
          <option value="all">{i18n.t("mobile.archive.projectAll")}</option>
          {(data?.projects ?? []).map((p) => (
            <option key={p} value={p}>
              {p}
            </option>
          ))}
        </select>
        <span className="flex gap-1">
          {([1, 3, 7] as Days[]).map((d) => (
            <button
              key={d}
              type="button"
              data-testid={`archive-days-${d}`}
              onClick={() => setDays(d)}
              className={`rounded-lg px-2.5 py-1.5 text-xs ${d === days ? "bg-[var(--btnp)] text-[var(--btnpt)]" : "bg-[var(--cb)] text-[var(--tx)]"}`}
            >
              {i18n.t("mobile.archive.days", { d })}
            </button>
          ))}
        </span>
      </div>

      {error && (
        <div className="py-8 text-center text-sm text-[var(--mut)]">
          {i18n.t("mobile.archive.loadFailed")}
          <button
            type="button"
            data-testid="archive-retry"
            className="ml-2 underline"
            onClick={() => void load(days)}
          >
            {i18n.t("mobile.archive.retry")}
          </button>
        </div>
      )}
      {!error && data === null && (
        <p className="py-8 text-center text-sm text-[var(--mut)]">
          {i18n.t("mobile.detail.loading")}
        </p>
      )}
      {!error && data && rows.length === 0 && (
        <p className="py-8 text-center text-sm text-[var(--mut)]">
          {emptyStateText(days, tool, project)}
        </p>
      )}
      <div className="flex flex-col gap-2 pb-8">
        {rows.map((s) => (
          <button
            key={JSON.stringify([s.agentType, s.sessionId, s.instanceId])}
            type="button"
            data-testid={`archive-card-${s.sessionId}`}
            onClick={() => onOpenCard(s)}
            className="rounded-xl border border-[var(--cb)] px-3 py-2.5 text-left enabled:hover:bg-[var(--cbg)]"
          >
            <div className="flex items-baseline justify-between">
              <span className="flex min-w-0 items-center gap-1.5">
                {/* 软归档活会话徽标（体验批二）：未结束、看板隐藏中，详情页可移回 */}
                {s.hiddenAlive && (
                  <span
                    data-testid="alive-badge"
                    className="shrink-0 rounded-full bg-green-100 px-1.5 py-0.5 text-[10px] text-green-700 dark:bg-green-900/40 dark:text-green-300"
                  >
                    {i18n.t("mobile.archive.aliveBadge")}
                  </span>
                )}
                <span className="truncate text-sm font-medium">{s.projectName}</span>
              </span>
              <span className="shrink-0 text-xs text-[var(--mut)]">
                {formatRelativeTime(s.lastSeenAt, now)}
                {i18n.language.startsWith("zh") ? "" : " · "}
                {i18n.t(s.hiddenAlive ? "mobile.archive.alive" : "mobile.archive.ended")}
              </span>
            </div>
            <div className="mt-0.5 text-xs text-[var(--mut)]">
              {chipLabel(s.agentType, s.form)} · {s.title ?? i18n.t("mobile.board.untitled")}
            </div>
          </button>
        ))}
      </div>
    </div>
  );
}

/** 历史会话工作区（T10，spec §10.1/§10.3）：宽屏（T06 tier ≥ 2）列表与详情并排；
 *  窄屏单列「列表 → 详情 → 返回列表」。列表常驻挂载，天数和筛选不因查看详情重置；
 *  详情首次打开后保持挂载，返回列表只隐藏，重开同一条时保留归档内阅读位置。 */
export function ArchiveWorkspace({
  tier,
  onExit,
  onUnpaired,
  hostId = null,
}: {
  tier: WidthTier;
  onExit: () => void;
  onUnpaired: (epoch: number) => void;
  /** 只接受 App 已核对的主机身份；本组件不得独立换绑恢复目标。 */
  hostId?: string | null;
}) {
  const wide = tier >= 2;
  const [viewing, setViewing] = useState<ArchivedSession | null>(null);
  // 详情保持挂载的最后一条记录：返回列表时只隐藏不卸载（保留消息与滚动位置）
  const [lastDetail, setLastDetail] = useState<ArchivedSession | null>(null);
  // 详情内移除/移回成功 → 列表重拉（天数与项目筛选由 ArchiveBoard 自持不变）；
  // refreshEpoch 记录该归档操作开始时的配对代际，过期则列表不发后续请求
  const [refreshKey, setRefreshKey] = useState(0);
  const [refreshEpoch, setRefreshEpoch] = useState<number | undefined>(undefined);
  const [hostName, setHostName] = useState<string | null>(null);
  const listPaneRef = useRef<HTMLDivElement>(null);
  const listScrollTopRef = useRef(0);

  // 恢复操作说明需要主机名（只读 GET，失败回退「当前配对主机」）
  useEffect(() => {
    let alive = true;
    fetchHost()
      .then((payload) => {
        if (alive) setHostName(payload?.host?.name ?? null);
      })
      .catch(() => {
        /* 主机名仅是操作说明的辅助信息，不阻塞归档浏览 */
      });
    return () => {
      alive = false;
    };
  }, []);

  const openDetail = useCallback((session: ArchivedSession) => {
    listScrollTopRef.current = listPaneRef.current?.scrollTop ?? 0;
    setViewing(session);
    setLastDetail(session);
  }, []);

  const closeDetail = useCallback(() => setViewing(null), []);

  // 窄屏返回列表：外层滚动容器的 scrollTop 在隐藏期间不保证保留，显式还原
  useLayoutEffect(() => {
    if (wide || viewing !== null) return;
    const el = listPaneRef.current;
    if (el !== null) el.scrollTop = listScrollTopRef.current;
  }, [wide, viewing]);

  return (
    <div
      data-testid="archive-workspace"
      data-mode={wide ? "wide" : "narrow"}
      className={
        wide ? "flex h-dvh text-[var(--tx)]" : "relative h-dvh overflow-hidden text-[var(--tx)]"
      }
    >
      <div
        ref={listPaneRef}
        data-testid="archive-list-pane"
        hidden={!wide && viewing !== null}
        className={
          wide
            ? "h-full w-[360px] shrink-0 overflow-y-auto border-r border-[var(--cb)]"
            : "h-full overflow-y-auto"
        }
      >
        <ArchiveBoard
          onBack={onExit}
          onOpenCard={openDetail}
          onUnpaired={onUnpaired}
          embedded
          refreshKey={refreshKey}
          refreshEpoch={refreshEpoch}
          hostId={hostId}
        />
      </div>
      <div
        data-testid="archive-detail-pane"
        hidden={!wide && viewing === null}
        className={wide ? "h-full min-w-0 flex-1" : "absolute inset-0 z-10 h-full bg-[var(--pg)]"}
      >
        {lastDetail !== null && (
          <div data-testid="archive-detail-content" hidden={viewing === null} className="h-full">
            <ArchiveDetail
              key={JSON.stringify([
                hostId,
                lastDetail.agentType,
                lastDetail.sessionId,
                lastDetail.instanceId,
                lastDetail.archiveVersion,
              ])}
              session={lastDetail}
              onBack={closeDetail}
              onArchiveChanged={(epoch) => {
                if (!isPairingEpochCurrent(epoch)) return;
                setRefreshEpoch(epoch);
                setRefreshKey((key) => key + 1);
              }}
              embedded
              active={viewing !== null}
              hostName={hostName}
              hostId={hostId}
            />
          </div>
        )}
        {viewing === null && (
          <div
            data-testid="archive-detail-placeholder"
            className="flex h-full items-center justify-center px-6 text-center text-sm text-[var(--mut)]"
          >
            {i18n.t("mobile.archive.selectHint")}
          </div>
        )}
      </div>
    </div>
  );
}
