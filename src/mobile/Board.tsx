import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import {
  Archive,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  Folder,
  GripVertical,
  Languages,
  Moon,
  PanelLeft,
  Pin,
  Plus,
  Power,
  Settings,
  Sun,
  Volume2,
  VolumeX,
} from "lucide-react";
import {
  displaySessionSummary,
  displaySessionTitle,
  hasOpenCodeWindowPid,
  openCodeMultiWindowIds,
} from "@/lib/sessionWindow";
import CreateSessionSheet from "./CreateSessionSheet";
import logoLight from "./assets/logo-light.png";
import logoDark from "./assets/logo-dark.png";
import {
  closeSession,
  connectEvents,
  fetchHost,
  fetchSessions,
  currentConfirmedHostId,
  hideSession,
  rememberConfirmedHostId,
  type HostPayload,
} from "./api";
import { currentAccent, currentUiConfigRevision, subscribeUiConfig, toggleTheme } from "./theme";
import { applyConnectLanguage, fetchConnectPayload, switchMobileLanguage } from "./language";
import { playCompletionChime, toggleSoundEnabled } from "./sound";
import { currentRemotePreferences, subscribeRemotePreferences } from "./remote-preferences";
import i18n from "@/i18n";
import type { UiLanguage } from "@/i18n/language-prefs";
import {
  STATUS_COLOR_KIND,
  STATUS_DOT_COLOR,
  STATUS_LABEL_KEYS,
  TOOL_BRAND_COLORS,
  TOOL_BRAND_COLORS_DARK,
  TOOL_LABEL_KEYS,
  applyTransition,
  filterBoardSessions,
  filterByAgent,
  filterEnabledTools,
  formatRelativeTime,
  formatTransition,
  sessionIdentityKey,
  sortChipsByActivity,
  unknownWindow,
  windowGeneration,
  type ToolFilter,
} from "./board-logic";
import {
  projectBoardView,
  type BoardDensity,
  type BoardSort,
  type BoardViewMode,
} from "./board-view";
import {
  boardHostFingerprint,
  boardPreferencesStorageKey,
  createDefaultBoardPreferences,
  isSessionPinned,
  isValidHostIdentity,
  loadBoardPreferences,
  loadBoardPreferencesFromAuthority,
  moveProjectGroupRelativeTo,
  moveProjectGroupTo,
  saveBoardPreferenceOperationWithReceipt,
  togglePinnedSession,
  type BoardPreferenceOperation,
  type BoardPreferenceSaveReceipt,
  type BoardPreferences,
} from "./board-preferences";
import { currentPairingEpoch, isPairingEpochCurrent } from "./pairing-epoch";
import { ToolIcon } from "@/components/common/ToolIcon";
import {
  directionKey,
  isSameDirectionThrottled,
  sessionNotifyKey,
} from "@/lib/notification-throttle";
import type { AgentType, Session, SessionsResponse, TransitionEvent } from "@/types/session";

const POLL_MS = 3000;
/** F05 修复轮 1：/host 身份载荷的有限重试（一次失败不得让整次挂载永久点不开） */
const HOST_FETCH_ATTEMPTS = 3;
const HOST_RETRY_DELAY_MS = 1200;
/** 单次 /host 应用层超时：挂起请求必须计入一次重试并让位给下一次（F05 修复轮 2） */
const HOST_FETCH_TIMEOUT_MS = 5000;

/** 状态徽标淡底彩字（参考稿 01，2026-10-05 改版）：三色语义与 STATUS_COLOR_KIND
 *  同源（红=等待操作 / 黄=运行·思考·压缩 / 绿=完成·空闲），裸圆点退役 */
const BADGE_CLASS: Record<"red" | "yellow" | "green", string> = {
  red: "bg-[#FEE9E5] text-[#B3261E]",
  yellow: "bg-[#FBF3D9] text-[#8A6D00]",
  green: "bg-[#E3F2E7] text-[#1E7B34]",
};
/** SSE 模式低频对账周期（评审修复 R1）：transition 只更新已存在卡，新会话成员资格
 *  靠本周期一次全量拉取兜底。30s = 成员资格变化的最大可见延迟，远低于实时性要求，
 *  又不会对服务端构成轮询压力 */
const RECONCILE_MS = 30_000;
/** 相对时长的基准时钟刷新间隔：SSE 模式下无每拍拉取，时钟仍须走动
 *  （否则卡片上的「3 分钟前」会冻结在挂载时刻）。纯前端重算，零网络开销 */
const CLOCK_MS = 30_000;
/** 跃迁横幅存活时长（毫秒）：几秒后自动消失，不长期占据看板顶部 */
const BANNER_TTL_MS = 4000;
/** 同屏横幅上限：突发跃迁（批量会话同时变化）时不淹没会话列表 */
const MAX_BANNERS = 3;

// ==== T03 看板视图控件（三种排序 × 两种密度）====
// 可见标签沿用规格/ demo 的短标签；分组可达名说明这一组控件在控制什么。
const BOARD_SORTS: readonly BoardSort[] = ["time", "project", "status"];
const BOARD_DENSITIES: readonly BoardDensity[] = ["full", "compact"];
const SORT_LABEL_KEYS: Record<BoardSort, string> = {
  time: "mobile.board.sortTime",
  project: "mobile.board.sortProject",
  status: "mobile.board.sortStatus",
};
const DENSITY_LABEL_KEYS: Record<BoardDensity, string> = {
  full: "mobile.board.densityFull",
  compact: "mobile.board.densityCompact",
};

// ==== F2a/F2b（终审发现 C / 决策 4）：提醒三件套的静默门与同方向节流 ====
// 节流/记账口径抽在 @/lib/notification-throttle（桌面 useNotification 与本组件
// 双端同源，零依赖可进移动 bundle）

// P8e 折叠高度上限（溢出判定与裁剪样式的单一来源，fix round 1）：
// 36px = 单行 chips（24px）+ 行纵距（12px）——恰容纳一行、第二行起点恰在 36px 被完全裁掉
// （不留残影）。折叠态以此为固定 max-height（brief 明确要求）：auto-height 容器下
// scrollHeight === clientHeight 恒等，溢出判定会恒 false（折叠死功能）。
// 不变式（chips 行须用 gap-y-3）：chipHeight + rowGap ≥ 上限 ≥ chipHeight + paddingBottom，
// 下界防宽屏单行被误裁，上界防折叠态露出第二行残影。字号增大时两边界同向放宽，仍成立
const CHIPS_COLLAPSED_HEIGHT = 36;

/** 跃迁横幅条目：key = `工具-会话id`（展示层防叠键，见 pushBanner 注释） */
interface TransitionBanner {
  key: string;
  text: string;
}

type SnapshotSource = "rest" | "sse" | "refresh";

interface PendingArchive {
  owner: symbol;
  confirmed: boolean;
}

function isNewerSnapshot(
  snapshot: SessionsResponse | null,
  boot: string | null,
  version: number | null
): boolean {
  return (
    snapshot !== null &&
    typeof snapshot.bootId === "string" &&
    Number.isSafeInteger(snapshot.version) &&
    (snapshot.bootId !== boot || version === null || snapshot.version! > version)
  );
}

// 每张在板卡片保留一个独立水位。历史上已下板或尚未确认的目标才竞争 256 个槽位。
// OpenCode 的键还用于 pending 核对，必须保留其无损代际。
function transitionTarget(row: Session | TransitionEvent): string {
  const id = "sessionId" in row ? row.sessionId : row.id;
  return row.agentType === "opencode"
    ? JSON.stringify([id, row.pid, windowGeneration(row)])
    : JSON.stringify([row.agentType, id, row.dshInstanceId, row.pid]);
}

class BoardTransitionVersions {
  private visible = new Set<string>();
  private readonly latest = new Map<string, { agent: AgentType; version: number }>();
  private readonly evictedThrough = new Map<AgentType, number>();

  reset() {
    this.visible.clear();
    this.latest.clear();
    this.evictedThrough.clear();
  }

  replaceRows(rows: Session[], version: number | null) {
    const next = new Set<string>();
    for (const row of rows) {
      const key = transitionTarget(row);
      next.add(key);
      // 仅在新入板时继承对应工具的历史淘汰水位，防止低版补卡给过期事件续期。
      // 此后其它目标的淘汰不会再推高这张卡的水位。
      const floor = this.evictedThrough.get(row.agentType);
      if (floor !== undefined && !this.visible.has(key) && !this.latest.has(key)) {
        this.latest.set(key, { agent: row.agentType, version: floor });
      }
    }
    this.visible = next;
    // 全量快照已拦截更旧版本，删除水位时不推进历史淘汰门。
    if (version !== null) {
      for (const [key, entry] of this.latest) {
        if (entry.version < version) this.latest.delete(key);
      }
    }
    this.trimHistory();
  }

  accept(key: string, agent: AgentType, version: number, pending: boolean) {
    const previous = this.latest.get(key);
    if (previous && (version < previous.version || (version === previous.version && !pending))) {
      return false;
    }
    if (!previous && !this.visible.has(key) && version <= (this.evictedThrough.get(agent) ?? -1)) {
      return false;
    }
    this.latest.set(key, { agent, version });
    if (!previous && !this.visible.has(key)) this.trimHistory();
    return true;
  }

  private trimHistory() {
    if (this.latest.size <= 256) return;
    const history = [...this.latest].filter(([key]) => !this.visible.has(key));
    if (history.length <= 256) return;
    // Map.set 更新版本不会移动插入位置。按版本淘汰，且旧工具的历史不能抑制其他工具。
    history.sort(([, a], [, b]) => a.version - b.version);
    for (const [key, { agent, version }] of history.slice(0, history.length - 256)) {
      this.latest.delete(key);
      this.evictedThrough.set(agent, Math.max(this.evictedThrough.get(agent) ?? -1, version));
    }
  }
}

function transitionIdentity(ev: TransitionEvent): string | null {
  if (!Number.isSafeInteger(ev.snapshotVersion) || (ev.snapshotVersion ?? -1) < 0) return null;
  if (ev.agentType !== "opencode") {
    return JSON.stringify([
      ev.bootId,
      ev.snapshotVersion,
      ev.agentType,
      ev.sessionId,
      ev.dshInstanceId,
      ev.pid,
    ]);
  }
  const generation = windowGeneration(ev);
  if (typeof generation !== "string" || ev.pid === undefined) return null;
  return JSON.stringify([
    ev.bootId ?? "",
    ev.snapshotVersion,
    ev.sessionId,
    ev.pid,
    generation,
    ev.from,
    ev.to,
  ]);
}

/** 偏好字段名：用于记住「/host 到达前用户已经改过哪些字段」，装载时只合并这些字段 */
type PreferenceField = "sort" | "density" | "pinned" | "projectOrder";

/** F08：/host 到达前的用户动作（仅内存日志，装载时按发生顺序重放到磁盘记录上）。
 *  置顶/移组不能用「早动作后的整字段快照」覆盖磁盘——那会吞掉磁盘里其它置顶/组序；
 *  排序/密度是单值字段，仍走 earlyPreferenceFieldsRef 的整字段覆盖。 */
type EarlyPreferenceOp = Extract<BoardPreferenceOperation, { kind: "pin" | "moveProject" }>;

/** 项目组拖拽会话：handle/pointerId 用于松手/取消时释放指针捕获 */
interface ProjectDragSession {
  path: string;
  targetPath: string | null;
  pointerId: number | null;
  handle: HTMLElement | null;
}

/** 看板会话/归档的稳定键：与 board-logic / board-view 共用 `${agentType}:${id}` 口径 */
const boardSessionKey = sessionIdentityKey;

function applyPendingArchives(
  snapshot: SessionsResponse,
  pending: Map<string, PendingArchive>
): SessionsResponse {
  if (pending.size === 0) return snapshot;
  let removed = 0;
  let removedWaiting = 0;
  const sessions = snapshot.sessions.filter((session) => {
    if (!pending.has(boardSessionKey(session))) return true;
    removed += 1;
    if (session.status === "waiting") removedWaiting += 1;
    return false;
  });
  if (removed === 0) return snapshot;
  return {
    ...snapshot,
    sessions,
    totalCount: Math.max(0, snapshot.totalCount - removed),
    waitingCount: Math.max(0, snapshot.waitingCount - removedWaiting),
  };
}

function settleConfirmedArchives(
  snapshot: SessionsResponse,
  pending: Map<string, PendingArchive>
): void {
  void snapshot;
  // 只有归档回执后发起且通过代际闸的权威快照可结算遮罩；卡片可能已被另一设备恢复。
  for (const [key, archive] of pending) {
    if (archive.confirmed) pending.delete(key);
  }
}

// 提醒音（M3 Task 6 提醒三件套之二）：合成音实现与开关已抽到 ./sound.ts
// （两音上行 + 包络；复用桌面 12 音效资产不可行——资产不在移动产物内，见该文件注释）。
// 本组件只负责**何时响**：见 handleTransition 的转绿过滤 + 5 秒同色去重，
// 口径照抄桌面 hooks/useNotification（currColor === "green" + lastNotified）。

/** T06 修复：看板自身栏宽低于该值时收为紧凑页头（ab/abc 的窄甲栏同样适用）。
 *  以栏宽而非视口宽度判定——桌面宽窗里的甲乙/甲乙丙同样可能只有 ~330px 甲栏。 */
export const BOARD_COMPACT_HEADER_WIDTH_PX = 480;

interface BoardProps {
  /** 首次成功拉到数据时回调（一次）：探测成功信号，App 由此把 paired null→true（已配对设备免重配） */
  onPaired: () => void;
  /** 收到 403（设备失效）时回调：App 切回配对页。F05 修复轮 1：携带发起请求时
   *  捕获的 pairingEpoch；App 只接受当前代际的回调（B 配对后 A 的迟到 403 作废）。 */
  onUnpaired: (epoch: number) => void;
  /** F05：/host 载荷到达后上报主机指纹（`name|platform`）。App 用它把工作区与
   *  远程偏好切到「origin + 已核实主机身份」的 scope；未上报前不得恢复旧状态 */
  /** C04 / R05：`null` = 身份**未确认**（宿主缺 `hostId`）。
   *  App 必须据此作废任何已确认的旧身份，而不是把它当成一台「新主机」。 */
  onHostIdentity?: (fingerprint: string | null) => void;
  /** 卡片点击回调（M3 Task 8）：进入会话详情；缺省时卡片不可点（既有测试/用法不受影响） */
  onOpenSession?: (session: Session) => void;
  /** 当前会话稳定身份（agentType:id）；只驱动选中呈现，不改变打开行为。 */
  selectedSessionKey?: string | null;
  /** 历史入口点击回调（历史会话区 spec §7.1）：进入归档历史页 */
  onOpenHistory: () => void;
  /** T1 活状态流：看板数据每拍更新（SSE 快照/跃迁、降级 3s 轮询、30s 对账）时
   *  上报当前会话列表。App 据此把进入详情时定格的 selected 快照按会话身份对齐到
   *  活会话——停留详情页期间状态自动更新（红卡/总结横幅自动切换），不另起轮询 */
  onSessionsChanged?: (sessions: Session[]) => void;
  /** 已通过主机、启动代和版本校验的每一张全量快照。React 合帧前保留原窗失联事实。 */
  onAcceptedSnapshot?: (sessions: Session[]) => void;
  /** R08：原创建请求是否仍在跟踪。App 持有该生命周期，Sheet 关闭只隐藏。 */
  createRequestActive?: boolean;
  onCreateRequestActiveChange?: (active: boolean) => void;
  /** C11：看板齿轮菜单 → 打开远程设置（App 持页面层）。 */
  onOpenSettings?: (returnFocus?: HTMLElement | null) => void;
  settingsTriggerRef?: React.RefObject<HTMLButtonElement | null>;
  /** C11：看板齿轮菜单 → 打开既有工作区布局控件（仅看板时仍可切回其他组合）。 */
  onOpenLayout?: () => void;
}

// 移动看板：主通道为 SSE（快照首帧 + 跃迁增量），断流 2 次降级为 3s 轮询。
// 数据流：connectEvents 的 snapshot → setData（含挂载探测）；transition → 卡片实时刷新
// + 横幅/提示音/振动提醒；降级 → 交给下方轮询 effect（复用 tick 的 in-flight 守卫）。
// 失败口径：403 → 回配对页（只由 fetchSessions 的 null 触发，SSE 断流不算）；
// 网络异常 → 保留上次数据 + 错误横幅继续重试（不白屏、不误踢回配对页）。
export default function Board({
  onPaired,
  onUnpaired,
  onOpenSession,
  selectedSessionKey = null,
  onOpenHistory,
  onSessionsChanged,
  onAcceptedSnapshot,
  onHostIdentity,
  createRequestActive,
  onCreateRequestActiveChange,
  onOpenSettings,
  settingsTriggerRef,
  onOpenLayout,
}: BoardProps) {
  const [data, setData] = useState<SessionsResponse | null>(null);
  const [loadError, setLoadError] = useState(false);
  /** **C06 / R09**：偏好**尚未保存**（存储不可用 / 配额满 / 外机槽位）。
   *  粘性：后续某次成功**不**清除它——早前那次失败的操作已不在磁盘上，
   *  清除提示等于「显示已保存而刷新丢失」。只在本机身份重置/重挂载时清。 */
  const [prefsSaveError, setPrefsSaveError] = useState(false);
  // SSE 已降级（连续 2 次失败）：单向闩——置位后由轮询 effect 接管数据拉取；
  // 不做「轮询期间试回 SSE」（YAGNI，M3 不要求；服务端恢复后刷新页面即重连）
  const [degraded, setDegraded] = useState(false);
  // 跃迁横幅（提醒三件套之一）：SSE transition 边沿驱动，见 pushBanner
  const [banners, setBanners] = useState<TransitionBanner[]>([]);
  // 页头品牌行（P8a/P8b）：host 信息运行期不变，挂载时拉一次即可，不随轮询重复。
  // 失败口径（与轮询不同）：拉取失败 / 403 一律静默降级为不显示——设备有效性只以
  // 会话拉取的 403 为准，品牌行只是展示层，不参与配对状态机
  const [host, setHost] = useState<HostPayload["host"] | null>(null);
  /** F05 修复轮 1：/host 重试耗尽（或载荷非法）→ 显示可见原因与显式重试入口 */
  const [hostFailed, setHostFailed] = useState(false);
  /** 显式重试计数：递增触发 /host effect 重跑（有限自动重试后仍失败时可用） */
  const [hostRetryNonce, setHostRetryNonce] = useState(0);
  /** F05：主机身份上报回调放 ref——/host effect 只随挂载跑一次，父层若传入
   *  非稳定引用也不得触发重复拉取。 */
  const onHostIdentityRef = useRef(onHostIdentity);
  useEffect(() => {
    onHostIdentityRef.current = onHostIdentity;
  }, [onHostIdentity]);
  // T06 修复：看板栏宽 → 紧凑页头。ResizeObserver 量自身栏宽（不是视口）：
  // 甲乙/甲乙丙里甲栏可能只有 300~350px；jsdom / 无布局环境回退 innerWidth。
  const boardRootRef = useRef<HTMLDivElement>(null);
  const [compactHeader, setCompactHeader] = useState(false);
  /** C11：看板齿轮是设置直达键；焦点归位仍回这个按钮。 */
  const settingsMenuTriggerRef = useRef<HTMLButtonElement>(null);
  const applyBoardWidth = useCallback((width: number) => {
    if (!Number.isFinite(width) || width <= 0) return;
    setCompactHeader(width < BOARD_COMPACT_HEADER_WIDTH_PX);
  }, []);
  useEffect(() => {
    const el = boardRootRef.current;
    const read = () => {
      const width =
        el !== null && el.clientWidth > 0
          ? el.clientWidth
          : typeof window === "undefined"
            ? 0
            : window.innerWidth;
      applyBoardWidth(width);
    };
    read();
    const Observer = typeof ResizeObserver !== "undefined" ? ResizeObserver : null;
    const observer =
      Observer !== null && el !== null
        ? new Observer((entries) => {
            const width = entries[0]?.contentRect.width;
            if (width !== undefined) applyBoardWidth(width);
          })
        : null;
    if (el !== null) observer?.observe(el);
    window.addEventListener("resize", read);
    return () => {
      observer?.disconnect();
      window.removeEventListener("resize", read);
    };
  }, [applyBoardWidth]);
  // P8d 受管工具名单：与 host 同源一次拉取（enabledTools 来自后端 dao::agent_tool）。
  // null = host 未到（竞态窗口）：chips 只显示「全部」，不猜全量八工具
  const [enabledTools, setEnabledTools] = useState<Set<string> | null>(null);
  // 安装探测名单（P1-9，2026-10-03）：与 host 同源一次拉取（installedTools 来自后端
  // PATH 探测）。null = host 未到（与 enabledTools 同竞态口径，不猜）
  const [installedTools, setInstalledTools] = useState<Set<string> | null>(null);
  const [filter, setFilter] = useState<ToolFilter>("all");
  // T04 看板个人偏好：排序 / 密度 / 置顶记录 / 项目手动组序收在一条版本化记录里。
  // 初始为内存默认值（时间 + 完整卡片）；/host 载荷到达后装载当前主机的独立槽位。
  // persistFingerprintRef = null 表示本会话暂不落盘（主机未知或存储不可用），此时
  // 用户动作仍即时生效、刷新后丢弃；/host 到达前用户改过的字段会在装载时合并保留。
  const [preferences, setPreferences] = useState<BoardPreferences>(() =>
    createDefaultBoardPreferences()
  );
  const preferencesRef = useRef(preferences);
  /** 已确认主机的读身份；首开存储失败时也保留，供 focus/pageshow 重试。 */
  const preferenceFingerprintRef = useRef<string | null>(null);
  const persistFingerprintRef = useRef<string | null>(null);
  /** 权威视图 token：只有 `(height, clock)` 不低于当前值时才覆盖本页显示。 */
  const viewTokenRef = useRef<{ height: number; clock: number } | null>(null);
  /** 在途保存数：>0 时推迟 storage/focus 等刷新，归零后合并执行一次。 */
  const pendingSaveCountRef = useRef(0);
  const refreshDeferredRef = useRef(false);
  /** 本页最近一次用户动作序号：只有最新动作的保存回执才允许覆盖乐观态。 */
  const localPreferenceSeqRef = useRef(0);
  const latestReceiptRef = useRef<{
    seq: number;
    fingerprint: string;
    receipt: BoardPreferenceSaveReceipt;
  } | null>(null);
  /** 任一保存真实失败后，保留本页乐观态，不再用缺少该动作的权威视图覆盖。 */
  /** 保存失败的本地动作：权威视图应用后按序重放，只保留失败动作的乐观影响。 */
  const failedOperationsRef = useRef<{ seq: number; operation: BoardPreferenceOperation }[]>([]);
  /** 主机代际：旧主机未完成保存的 finally 不得改动新主机的在途计数/刷新。 */
  const saveGenerationRef = useRef(0);
  /** 跨页刷新入口（由 effect 注入；保存归零时唤醒）。 */
  const requestRefreshRef = useRef<() => void>(() => undefined);
  /** /host 是否已处理完成（含异常载荷）；false 期间的用户动作记入 early 集合 */
  const hostLoadedRef = useRef(false);
  /** /host 到达前用户已修改的偏好字段（排序/密度装载时只覆盖这些字段，其余吃磁盘记录） */
  const earlyPreferenceFieldsRef = useRef<Set<PreferenceField>>(new Set());
  /** F08：/host 到达前的置顶/移组动作日志（按发生顺序；仅内存、不落盘）。
   *  装载时以磁盘记录为底逐条重放——整字段快照会覆盖磁盘里其它置顶与组序。 */
  const earlyOpsRef = useRef<EarlyPreferenceOp[]>([]);
  // 项目组拖拽态（指针位置判定目标组；拖拽只改本地组序，不触碰会话数据）
  const [projectDrag, setProjectDrag] = useState<{
    path: string;
    targetPath: string | null;
  } | null>(null);
  const projectDragRef = useRef<ProjectDragSession | null>(null);
  // 项目组折叠：本地视图状态（不入库、不影响数据与筛选）。key = 归一化完整目录。
  const [collapsedProjects, setCollapsedProjects] = useState<ReadonlySet<string>>(() => new Set());
  // P8e 多行折叠：chips 内容超一行时折叠为一行 + 展开/收起按钮（无溢出无按钮）。
  // chipsExpanded 跨溢出周期保留（Minor ③ 行为与注释对齐）：溢出消失时按钮隐藏但展开态
  // 不回写——内容本就放得下，保持展开无副作用；下次溢出时沿用用户上次的选择
  const [chipsOverflow, setChipsOverflow] = useState(false);
  const [chipsExpanded, setChipsExpanded] = useState(false);
  // 相对时长的基准时钟：数据变化时刷新 + CLOCK_MS 定时走动（react-hooks/purity
  // 禁止渲染期直接调 Date.now）
  const [now, setNow] = useState(() => Date.now());
  // P8f 日/夜双皮肤 + 提示音总开关（T07）：读同一份按主机隔离的本地偏好记录，
  // 与远程设置页双向同值；真实 DOM 类仍由 toggleTheme 直接切（非渲染派生），
  // 订阅快照只驱动按钮图标/可达名，因此设置页改动返回看板后立即反映。
  const remotePreferences = useSyncExternalStore(
    subscribeRemotePreferences,
    currentRemotePreferences,
    currentRemotePreferences
  );
  const theme = remotePreferences.theme;
  const soundOn = remotePreferences.sound;
  // 界面语言（三终端语言自适应 M4，U6 二值）：真值源 = i18n 生效语言（启动检测 /
  // 连接时重评估 / 手动切换同一出处），languageChanged 订阅把外部变化（连接时跟随
  // 桌面）同步进按钮；点击经 switchMobileLanguage 立即生效 + 钉住手动 + 桌面按设备
  // 记账（C-5；记账失败由入口经 formatInvokeError toast 如实提示，乐观显示不回滚
  // ——账本真值由下次连接收敛，见 ./language.ts 模块注）。
  // 按钮短码「ZH/EN」为语言代码自指（ISO 码永不被翻译），不入 i18n 键（豁免登记）
  const [lang, setLang] = useState<UiLanguage>(() => i18n.language as UiLanguage);
  useEffect(() => {
    const syncLang = () => setLang(i18n.language as UiLanguage);
    i18n.on("languageChanged", syncLang);
    return () => i18n.off("languageChanged", syncLang);
  }, []);
  /** 二值切换（无三态，U6）：乐观翻转按钮态 + 走切换生效入口（生效/钉住/记账一体）。 */
  const toggleLanguage = () => {
    const next: UiLanguage = lang === "zh" ? "en" : "zh";
    setLang(next);
    void switchMobileLanguage(next);
  };
  // 新建面板尚未受理时关闭即卸载；原请求开始跟踪后由 App 的 active 状态保留挂载，
  // 关闭 Sheet 只隐藏，重开继续同一 requestId。
  const [createOpen, setCreateOpen] = useState(false);
  const [localCreateActive, setLocalCreateActive] = useState(false);
  const createActive = createRequestActive ?? localCreateActive;
  const setCreateActive = useCallback(
    (active: boolean) => {
      setLocalCreateActive(active);
      onCreateRequestActiveChange?.(active);
    },
    [onCreateRequestActiveChange]
  );
  // 上次实际响铃记录：同会话 5 秒内重复翻转到绿色只响一次（防状态抖动连响）。
  // 口径照抄桌面 useNotification 的 lastNotified——消费者侧 UI 层防抖兜底，
  // 与 SessionWatcher 层的跃迁去重（铁律 4）不冲突：那层去的是「状态边沿」，
  // 这层去的是「同一会话在短时间内反复回到绿」的重复提醒
  const lastChimed = useRef<Map<string, number>>(new Map());
  // F2a 同方向记账：会话键（工具-id，与横幅 key 同口径）→ (from>to 方向键 → 上次提醒
  // 时刻)。按方向分存——交替抖动（黄→绿↔绿→黄）的两个边各自压 60s
  const lastFlapNotified = useRef<Map<string, Map<string, number>>>(new Map());
  // 首个成功快照/首拍只发一次 onPaired：防重复回调导致父级无谓重渲染；
  // 重挂载（403 后重配）时随组件自然复位
  const aliveRef = useRef(false);
  // in-flight 守卫：慢网下上一拍未返回时跳过新拍，防早发慢到的旧响应覆盖新数据
  const inFlightRef = useRef<AbortController | null>(null);
  // data 镜像 ref（体验批二）：handleTransition 是稳定引用（SSE 订阅不重连），
  // 需要在回调内读最新会话列表判断「跃迁会话是否已知」时经本 ref 取
  const dataRef = useRef(data);
  const remoteDataRef = useRef<SessionsResponse | null>(null);
  useEffect(() => {
    dataRef.current = data;
  }, [data]);
  // 归档操作前启动的 REST 请求必须失效；每次接受新数据也推进 revision，拒绝较早快照压过 SSE。
  const responseGenerationRef = useRef(0);
  const dataRevisionRef = useRef(0);
  /** C04：身份未对齐的最近一份快照/REST 载荷；/host 确认同主后消费，否则丢弃。 */
  const pendingHostSourceRef = useRef<SnapshotSource>("rest");
  const pendingHostDataRef = useRef<SessionsResponse | null>(null);
  const hostConflictRef = useRef(false);
  const hostConflictRevisionRef = useRef(0);
  /** C04：看到未对齐载荷时立即触发 /host 复核（不必等 30s 轮询）。 */
  const hostRecheckRef = useRef<(() => void) | null>(null);
  const fullSnapshotVersionRef = useRef<number | null>(null);
  const streamFloorRef = useRef<number | null>(null);
  const appliedVersionRef = useRef<number | null>(null);
  const retiredBootsRef = useRef(new Set<string>());
  const snapshotBootRef = useRef<string | null>(null);
  const pendingTransitionsRef = useRef(
    new Map<string, { event: TransitionEvent; expires: number; identity: string }>()
  );
  const consumedTransitionsRef = useRef(new Map<string, number>());
  const [transitionVersions] = useState(() => new BoardTransitionVersions());
  const reconcileTransitionsRef = useRef<(snapshot: SessionsResponse) => void>(() => {});
  // 归档时关闭旧 EventSource；闭包捕获旧代次的晚到回调直接丢弃。
  const eventGenerationRef = useRef(0);
  const eventStopRef = useRef<(() => void) | null>(null);
  const startEventsRef = useRef<() => void>(() => {});
  const stopEventsRef = useRef<() => void>(() => {});
  const degradedRef = useRef(false);
  const pendingArchivesRef = useRef(new Map<string, PendingArchive>());
  const boardLifetimeRef = useRef(0);
  const activeArchiveTokensRef = useRef(new Set<symbol>());
  useEffect(
    () => () => {
      boardLifetimeRef.current += 1;
      responseGenerationRef.current += 1;
      eventGenerationRef.current += 1;
      inFlightRef.current?.abort();
      inFlightRef.current = null;
      pendingArchivesRef.current.clear();
      activeArchiveTokensRef.current.clear();
    },
    []
  );
  // 横幅自动消失定时器（键 = 横幅 key）：同会话新跃迁覆盖旧横幅时须撤销旧定时器，
  // 否则旧定时器会提前清掉新横幅
  const bannerTimers = useRef(new Map<string, ReturnType<typeof setTimeout>>());

  const pairingInvalidatedRef = useRef(false);
  // 403 判定配对失效，不参与快照版本比较。只接受本次挂载和当前配对的响应。
  const invalidatePairing = useCallback(
    (epoch: number) => {
      if (!isPairingEpochCurrent(epoch)) return;
      pairingInvalidatedRef.current = true;
      onUnpaired(epoch);
    },
    [onUnpaired]
  );
  const syncInitialEventEpochRef = useRef<() => void>(() => {});
  /** 首个成功快照/首拍：探测信号只发一次（SSE 快照与降级轮询两路共用，防语义分叉） */
  const notifyPairedOnce = useCallback(() => {
    if (aliveRef.current) return;
    aliveRef.current = true;
    onPaired(); // 首拍成功（首拍 = 探测）：通知 App 配对仍有效，只发一次
    syncInitialEventEpochRef.current();
  }, [onPaired]);

  /** 与协议一致的「可变目标」：同一目标后写者覆盖先写者。 */
  const preferenceTarget = useCallback((operation: BoardPreferenceOperation): string => {
    switch (operation.kind) {
      case "view":
        return `view:${operation.field}`;
      case "pin":
        return `pin:${operation.key}`;
      case "moveProject":
        return "projectOrder";
    }
  }, []);

  /** 单条操作应用（用于把保存失败的本地动作重放到权威视图上）。 */
  const applyOperationToPreferences = useCallback(
    (current: BoardPreferences, operation: BoardPreferenceOperation): BoardPreferences => {
      switch (operation.kind) {
        case "view":
          return { ...current, view: { ...current.view, [operation.field]: operation.value } };
        case "pin": {
          const pinned = { ...current.pinned };
          if (operation.pinned) pinned[operation.key] = operation.at;
          else delete pinned[operation.key];
          return { ...current, pinned };
        }
        case "moveProject":
          return {
            ...current,
            projectOrder: moveProjectGroupRelativeTo(
              current.projectOrder,
              operation.visibleProjectPaths,
              operation.movedPath,
              operation.targetPath,
              operation.before
            ),
          };
      }
    },
    []
  );

  /**
   * 应用权威视图：token 单调。`height=0` 的盲提交回执只表示已落盘，
   * 不携带可验证的完成前缀——保留本页乐观态，不应用低 token。
   * 保存失败的动作不冻结后续权威同步：应用权威视图后按原顺序重放这些动作。
   */
  const applyAuthoritativePreferences = useCallback(
    (
      fingerprint: string,
      preferences: BoardPreferences,
      height?: number,
      clock?: number,
      options: { allowZeroHeight?: boolean } = {}
    ) => {
      if (persistFingerprintRef.current !== fingerprint || hostConflictRef.current) return;
      let merged = preferences;
      for (const entry of failedOperationsRef.current) {
        merged = applyOperationToPreferences(merged, entry.operation);
      }
      if (height !== undefined && clock !== undefined) {
        // height=0 仅可信只读预览可显示；非权威保存回执/低 token 不覆盖乐观态。
        if (height <= 0 && !options.allowZeroHeight) return;
        const current = viewTokenRef.current;
        if (
          current !== null &&
          (height < current.height || (height === current.height && clock < current.clock))
        ) {
          return;
        }
        viewTokenRef.current = { height, clock };
      }
      // 兼容读（无 token）与权威读共用同一「保留失败动作」的显示路径。
      preferencesRef.current = merged;
      setPreferences(merged);
    },
    [applyOperationToPreferences]
  );

  /**
   * 保存一个操作（回执入口）。
   *
   * - 失败（null）：只置 `prefsSaveError`，保留本页乐观态；
   * - 成功：登记最新回执；所有在途保存归零且这是最后一次用户动作时，
   *   才按 token 单调应用权威合并结果（避免慢回执覆盖后续乐观动作）；
   * - 盲提交回执 height=0：保留乐观态、不推进 token（见上方注释）。
   */
  const trackPreferenceSave = useCallback(
    (fingerprint: string, operation: BoardPreferenceOperation) => {
      const generation = saveGenerationRef.current;
      const seq = (localPreferenceSeqRef.current += 1);
      pendingSaveCountRef.current += 1;
      void saveBoardPreferenceOperationWithReceipt(fingerprint, operation)
        .then((saved) => {
          if (
            generation !== saveGenerationRef.current ||
            persistFingerprintRef.current !== fingerprint
          ) {
            return;
          }
          if (saved === null) {
            failedOperationsRef.current.push({ seq, operation });
            setPrefsSaveError(true);
            return;
          }
          if (latestReceiptRef.current === null || seq > latestReceiptRef.current.seq) {
            latestReceiptRef.current = { seq, fingerprint, receipt: saved };
          }
          // 更晚的成功动作覆盖同目标的更早失败乐观态。
          const target = preferenceTarget(operation);
          failedOperationsRef.current = failedOperationsRef.current.filter(
            (entry) => entry.seq > seq || preferenceTarget(entry.operation) !== target
          );
        })
        .catch(() => {
          if (
            generation === saveGenerationRef.current &&
            persistFingerprintRef.current === fingerprint
          ) {
            failedOperationsRef.current.push({ seq, operation });
            setPrefsSaveError(true);
          }
        })
        .finally(() => {
          if (generation !== saveGenerationRef.current) return;
          pendingSaveCountRef.current = Math.max(0, pendingSaveCountRef.current - 1);
          if (pendingSaveCountRef.current > 0) return;
          const latest = latestReceiptRef.current;
          if (latest !== null && latest.fingerprint === fingerprint) {
            applyAuthoritativePreferences(
              fingerprint,
              latest.receipt.preferences,
              latest.receipt.height,
              latest.receipt.clock
            );
          }
          if (refreshDeferredRef.current) {
            refreshDeferredRef.current = false;
            requestRefreshRef.current();
          }
        });
    },
    [applyAuthoritativePreferences, preferenceTarget]
  );

  /** 偏好唯一写点（T04）：只由用户动作调用；先更新内存态，再在主机指纹已确认时
   *  异步提交。渲染/投影本身不调用本函数——仅渲染不产生写盘。
   *  field 用于记录 /host 到达前的早动作：装载磁盘记录时只覆盖这些字段，
   *  避免 host 晚到把用户刚切好的排序/密度/置顶吞掉。
   *  earlyOps（F08）：/host 到达前的置顶/移组动作，按发生顺序入内存日志，
   *  装载时在磁盘记录上逐条重放（整字段快照会吞掉磁盘里的其它置顶/组序）。 */
  const commitPreferences = useCallback(
    (
      fields: readonly PreferenceField[],
      updater: (prev: BoardPreferences) => BoardPreferences,
      earlyOps?: readonly EarlyPreferenceOp[],
      operations?: readonly BoardPreferenceOperation[]
    ) => {
      // 已确认主机发生冲突时，冻结期间的动作不可在复核后补写。
      // 首次确认前仍保留早期动作，供初始主机加载时重放。
      if (hostLoadedRef.current && hostConflictRef.current) return;
      const next = updater(preferencesRef.current);
      if (next === preferencesRef.current) return;
      preferencesRef.current = next;
      setPreferences(next);
      if (!hostLoadedRef.current) {
        for (const field of fields) earlyPreferenceFieldsRef.current.add(field);
        if (earlyOps && earlyOps.length > 0) earlyOpsRef.current.push(...earlyOps);
      }
      const fingerprint = persistFingerprintRef.current;
      if (fingerprint !== null && operations !== undefined) {
        for (const operation of operations) {
          // C06：失败提示绑定保存发起时的 host 指纹——A 的迟到失败不得画到 B。
          trackPreferenceSave(fingerprint, operation);
        }
      }
    },
    [trackPreferenceSave]
  );

  /**
   * **T08 跨页偏好刷新**：IDB 是权威，本页只按 token 单调应用权威视图。
   *
   * 事件（storage / visibilitychange / focus / pageshow）只作唤醒；在途保存
   * （`pendingSaveCount > 0`）期间推迟刷新，归零后合并执行一次。权威读失败或
   * `canPersist=false` 时保留上次可信视图，不用默认值覆盖。
   */
  useEffect(() => {
    if (typeof window === "undefined") return;
    let alive = true;
    let scheduled = false;
    const refresh = async () => {
      for (let attempt = 0; attempt < 3; attempt += 1) {
        if (pendingSaveCountRef.current > 0) {
          refreshDeferredRef.current = true;
          return;
        }
        const fingerprint = preferenceFingerprintRef.current;
        if (fingerprint === null || hostConflictRef.current) return;
        const generationAtRead = saveGenerationRef.current;
        const seqAtRead = localPreferenceSeqRef.current;
        const loaded =
          (await loadBoardPreferencesFromAuthority(fingerprint)) ??
          loadBoardPreferences(fingerprint);
        if (
          !alive ||
          saveGenerationRef.current !== generationAtRead ||
          preferenceFingerprintRef.current !== fingerprint ||
          hostConflictRef.current
        ) {
          return;
        }
        // 读发起后用户又改了偏好/有保存在途：本次结果已过期，重读而不是覆盖乐观态。
        if (pendingSaveCountRef.current > 0) {
          refreshDeferredRef.current = true;
          return;
        }
        if (localPreferenceSeqRef.current !== seqAtRead) continue;
        if (!loaded.canPersist) return; // 保留上次可信视图与读身份，下个事件继续重试
        // 首开失败只暂时关闭写门；权威读恢复后在同一已确认主机上重新启用发布。
        persistFingerprintRef.current = fingerprint;
        if (loaded.height !== undefined && loaded.clock !== undefined) {
          applyAuthoritativePreferences(
            fingerprint,
            loaded.preferences,
            loaded.height,
            loaded.clock,
            { allowZeroHeight: true }
          );
        } else if (viewTokenRef.current === null) {
          // 旧 localStorage 兼容读（无 token）：与权威读共用失败动作重放路径。
          applyAuthoritativePreferences(fingerprint, loaded.preferences);
        }
        return;
      }
      refreshDeferredRef.current = true;
    };
    const schedule = () => {
      if (scheduled) {
        refreshDeferredRef.current = true;
        return;
      }
      scheduled = true;
      setTimeout(() => {
        scheduled = false;
        void refresh();
      }, 0);
    };
    requestRefreshRef.current = schedule;
    const onStorage = (event: StorageEvent) => {
      const prefix = boardPreferencesStorageKey(preferenceFingerprintRef.current ?? "__no-host__");
      if (event.key === null || event.key.startsWith(prefix)) schedule();
    };
    const onVisibility = () => {
      if (document.visibilityState !== "hidden") schedule();
    };
    const onFocus = () => schedule();
    const onPageShow = () => schedule();
    window.addEventListener("storage", onStorage);
    window.addEventListener("focus", onFocus);
    window.addEventListener("pageshow", onPageShow);
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      alive = false;
      requestRefreshRef.current = () => undefined;
      window.removeEventListener("storage", onStorage);
      window.removeEventListener("focus", onFocus);
      window.removeEventListener("pageshow", onPageShow);
      document.removeEventListener("visibilitychange", onVisibility);
    };
  }, [applyAuthoritativePreferences]);

  /**
   * C04 / R05：快照/REST 载荷的可信主机身份门（消费前与 `/host` 确认对齐）。
   * - 载荷带非空 hostId：必须与已确认 hostId 相等才消费；不等或尚未确认 → 暂存
   *   最近一份并立即触发 `/host` 复核，绝不先把未对齐数据画成当前主机视图。
   * - 缺失、空值或空字符串：身份不可确认，不暂存也不消费。
   */
  const acceptHostPayload = useCallback(
    (payload: SessionsResponse, source: SnapshotSource = "rest"): boolean => {
      const hostId = payload.hostId;
      // C04：进入冲突/待复核时冻结持久写入——旧确认主机的 persistFingerprint 不能
      // 继续把用户在重确认窗口里的偏好动作写进旧槽位。动作本身仍进 early 缓冲，
      // 待 /host 同机确认后重放；换机则丢弃（绝不把 A 的卡片动作转给 B）。
      const freezePersistence = () => {
        hostConflictRef.current = true;
        persistFingerprintRef.current = null;
      };
      if (typeof hostId !== "string" || hostId.trim() === "") {
        freezePersistence();
        hostConflictRevisionRef.current += 1;
        hostRecheckRef.current?.();
        return false;
      }
      const confirmed = currentConfirmedHostId();
      if (hostLoadedRef.current && confirmed !== "" && hostId === confirmed) return true;
      freezePersistence();
      hostConflictRevisionRef.current += 1;
      const previous = pendingHostDataRef.current;
      if (
        previous?.hostId === hostId &&
        previous?.bootId === payload.bootId &&
        previous?.version !== undefined &&
        payload.version !== undefined &&
        previous.version > payload.version
      )
        return false;
      pendingHostSourceRef.current = source;
      pendingHostDataRef.current = payload;
      hostRecheckRef.current?.();
      return false;
    },
    []
  );

  const resetSnapshotState = useCallback(() => {
    pendingArchivesRef.current.clear();
    activeArchiveTokensRef.current.clear();
    fullSnapshotVersionRef.current = null;
    streamFloorRef.current = null;
    appliedVersionRef.current = null;
    pendingTransitionsRef.current.clear();
    consumedTransitionsRef.current.clear();
    transitionVersions.reset();
    lastChimed.current.clear();
    lastFlapNotified.current.clear();
    for (const timer of bannerTimers.current.values()) clearTimeout(timer);
    bannerTimers.current.clear();
    setBanners([]);
  }, [transitionVersions]);
  const resetSnapshotHost = useCallback(() => {
    resetSnapshotState();
    retiredBootsRef.current.clear();
    snapshotBootRef.current = null;
    remoteDataRef.current = null;
    responseGenerationRef.current += 1;
    inFlightRef.current?.abort();
    inFlightRef.current = null;
  }, [resetSnapshotState]);

  const commitData = useCallback(
    (
      snapshot: SessionsResponse,
      clearError = false,
      full = true,
      local = false,
      source: SnapshotSource = "rest"
    ) => {
      if (
        full &&
        typeof snapshot.bootId === "string" &&
        snapshot.bootId !== snapshotBootRef.current
      ) {
        if (retiredBootsRef.current.has(snapshot.bootId)) return false;
        if (snapshotBootRef.current !== null) retiredBootsRef.current.add(snapshotBootRef.current);
        if (source === "rest") {
          stopEventsRef.current();
          queueMicrotask(() => startEventsRef.current());
        }
        const hadBoot = snapshotBootRef.current !== null;
        snapshotBootRef.current = snapshot.bootId;
        if (hadBoot) {
          inFlightRef.current?.abort();
          inFlightRef.current = null;
          responseGenerationRef.current += 1;
        }
        resetSnapshotState();
      }
      const version =
        Number.isSafeInteger(snapshot.version) && (snapshot.version ?? -1) >= 0
          ? snapshot.version!
          : null;
      if (
        full &&
        version !== null &&
        appliedVersionRef.current !== null &&
        version < appliedVersionRef.current
      ) {
        return false;
      }
      if (full && source === "sse") streamFloorRef.current = version;
      if (full && version !== null) {
        fullSnapshotVersionRef.current = version;
        appliedVersionRef.current = Math.max(appliedVersionRef.current ?? version, version);
      }
      if (full && source === "rest") settleConfirmedArchives(snapshot, pendingArchivesRef.current);
      // 归属判定完全在后端按进程代际完成；前端不记住「见过哪个 SID」。
      const sessions = filterBoardSessions(snapshot.sessions);
      const scoped =
        sessions.length === snapshot.sessions.length
          ? snapshot
          : {
              ...snapshot,
              sessions,
              totalCount: sessions.filter((session) => !session.windowDisconnected).length,
              waitingCount: sessions.filter(
                (session) => !session.windowDisconnected && session.status === "waiting"
              ).length,
            };
      if (full) {
        transitionVersions.replaceRows(scoped.sessions, version);
        onAcceptedSnapshot?.(scoped.sessions);
      }
      if (!local) remoteDataRef.current = scoped;
      const visible = applyPendingArchives(scoped, pendingArchivesRef.current);
      dataRef.current = visible;
      if (full) reconcileTransitionsRef.current(visible);
      dataRevisionRef.current += 1;
      setData(visible);
      setNow(Date.now());
      if (clearError) setLoadError(false);
      return true;
    },
    [resetSnapshotState, transitionVersions, onAcceptedSnapshot]
  );

  /** SSE 首帧快照（也是断线重连后的基线校正）：全量替换看板数据 */
  const handleSnapshot = useCallback(
    (s: SessionsResponse, source: "sse" | "refresh") => {
      // C04：身份未对齐的快照先暂存，等 /host 确认后再决定消费或丢弃。
      if (!acceptHostPayload(s, source)) return;
      notifyPairedOnce();
      commitData(s, true, true, false, source);
    },
    [acceptHostPayload, commitData, notifyPairedOnce]
  );

  /** 跃迁横幅入列（提醒三件套之一：横幅）。
   *  「同 sessionId 覆盖」是**展示层防叠**，不是数据去重——数据去重的唯一来源是服务端
   *  watcher（铁律 4），事件来一条我们显一条、音也响一次；这里只是保证同一会话的
   *  连续跃迁不会堆出多条横幅（后到的替换先到的，各自计时独立重置） */
  const pushBanner = useCallback((ev: TransitionEvent) => {
    // key 取 (工具, 会话 id)：与 watcher diff 同一唯一性口径——会话 id 只在工具内唯一，
    // 跨工具撞 id 不得互相顶掉横幅
    const generation = windowGeneration(ev);
    const key =
      ev.agentType === "opencode" && typeof generation === "string"
        ? JSON.stringify([ev.agentType, ev.sessionId, ev.pid ?? null, generation])
        : `${ev.agentType}-${ev.sessionId}`;
    const text = formatTransition(ev);
    setBanners((prev) =>
      [{ key, text }, ...prev.filter((b) => b.key !== key)].slice(0, MAX_BANNERS)
    );
    const old = bannerTimers.current.get(key);
    if (old) clearTimeout(old);
    bannerTimers.current.set(
      key,
      setTimeout(() => {
        bannerTimers.current.delete(key);
        setBanners((prev) => prev.filter((b) => b.key !== key));
      }, BANNER_TTL_MS)
    );
  }, []);

  /** 状态跃迁（watcher 已去重的边沿，铁律 4：本层不独立去重，来一条处理一条）：
   *  卡片实时刷新（F1.3「SSE 实时刷新」）+ 提醒三件套（横幅 / 提示音 / 振动）。
   *  **提示音只在「变为绿」（任务完成）时响**（2026-09-19 用户裁决，与桌面端统一）：
   *  按**目标颜色**判定——red→green 与 yellow→green 均响（口径同桌面
   *  useNotification 的 currColor === "green"）；黄态细分跃迁
   *  （processing↔thinking↔compacting）不响。修正前对任意状态值变化无条件响，
   *  一轮回合内多次黄态细分跃迁会连响数次（用户实测为噪声）。
   *  横幅与振动原为「每条跃迁都提醒」（最低打扰通道）；终审发现 C 起三件套共用
   *  两道门：F2b 打标静默 + F2a 同方向 60s 节流（见上方常量区注释） */
  const maybeChime = useCallback(
    (ev: TransitionEvent) => {
      if (!soundOn) return;
      if (STATUS_COLOR_KIND[ev.to] !== "green") return;
      // OpenCode 提醒按服务端冻结的 (SID, PID, FILETIME) 代际记账；其它工具
      // 保持既有 (agentType, sessionId) 键，避免跨工具/历史 SID 互相吞提醒。
      const chimeKey =
        ev.agentType === "opencode" && typeof windowGeneration(ev) === "string"
          ? `${ev.agentType}:${ev.sessionId}:${ev.pid ?? ""}:${windowGeneration(ev)}`
          : `${ev.agentType}:${ev.sessionId}`;
      const last = lastChimed.current.get(chimeKey);
      const nowMs = Date.now();
      if (last !== undefined && nowMs - last < 5000) return; // 5 秒同代际去重
      lastChimed.current.set(chimeKey, nowMs);
      playCompletionChime();
    },
    [soundOn]
  );

  const notifyTransition = useCallback(
    (ev: TransitionEvent) => {
      if (ev.flapFromSubagentActivity) return;
      const flapKey =
        ev.agentType === "opencode" && typeof windowGeneration(ev) === "string"
          ? `${ev.agentType}:${ev.sessionId}:${ev.pid ?? ""}:${windowGeneration(ev)}`
          : sessionNotifyKey(ev.agentType, ev.sessionId, ev.dshInstanceId);
      const fromColor = STATUS_COLOR_KIND[ev.from];
      const toColor = STATUS_COLOR_KIND[ev.to];
      const nowMs = Date.now();
      if (
        isSameDirectionThrottled(lastFlapNotified.current.get(flapKey), fromColor, toColor, nowMs)
      )
        return;
      const dirMap = lastFlapNotified.current.get(flapKey) ?? new Map<string, number>();
      dirMap.set(directionKey(fromColor, toColor), nowMs);
      lastFlapNotified.current.set(flapKey, dirMap);
      pushBanner(ev);
      maybeChime(ev);
      navigator.vibrate?.(200);
    },
    [maybeChime, pushBanner]
  );

  useEffect(() => {
    reconcileTransitionsRef.current = (snapshot) => {
      const now = performance.now();
      for (const [identity, expiry] of consumedTransitionsRef.current) {
        if (expiry <= now) consumedTransitionsRef.current.delete(identity);
      }
      for (const [key, pending] of pendingTransitionsRef.current) {
        if (pending.expires <= now) {
          pendingTransitionsRef.current.delete(key);
          consumedTransitionsRef.current.set(pending.identity, now + 35_000);
          continue;
        }
        const version = pending.event.snapshotVersion;
        if (
          !Number.isSafeInteger(snapshot.version) ||
          version === undefined ||
          snapshot.version! < version
        )
          continue;
        const generation = windowGeneration(pending.event);
        const rows = snapshot.sessions.filter(
          (row) =>
            row.agentType === "opencode" &&
            row.id === pending.event.sessionId &&
            row.pid === pending.event.pid &&
            windowGeneration(row) === generation
        );
        if (rows.length !== 1) continue;
        pendingTransitionsRef.current.delete(key);
        consumedTransitionsRef.current.set(pending.identity, now + 35_000);
        if (
          rows[0].windowIdentity === undefined &&
          rows[0].status === pending.event.to &&
          !pendingArchivesRef.current.has(boardSessionKey(rows[0]))
        )
          notifyTransition(pending.event);
      }
    };
  }, [notifyTransition]);

  const handleTransition = useCallback(
    (ev: TransitionEvent) => {
      // C04：跃迁同样必须来自已确认主机；未对齐的边沿丢弃并立即触发 /host 复核。
      if (
        typeof ev.hostId !== "string" ||
        ev.hostId.trim() === "" ||
        ev.hostId !== currentConfirmedHostId()
      ) {
        hostConflictRef.current = true;
        hostConflictRevisionRef.current += 1;
        hostRecheckRef.current?.();
        return;
      }
      if (hostConflictRef.current) return;
      if (!Object.prototype.hasOwnProperty.call(STATUS_COLOR_KIND, ev.to)) return;
      if (ev.bootId && snapshotBootRef.current && ev.bootId !== snapshotBootRef.current) return;
      const version =
        Number.isSafeInteger(ev.snapshotVersion) && (ev.snapshotVersion ?? -1) >= 0
          ? ev.snapshotVersion!
          : null;
      if (version !== null && streamFloorRef.current !== null && version <= streamFloorRef.current)
        return;
      if (
        version !== null &&
        fullSnapshotVersionRef.current !== null &&
        version < fullSnapshotVersionRef.current
      )
        return;
      const sameFullVersion = version !== null && version === fullSnapshotVersionRef.current;
      const identity = transitionIdentity(ev);
      const now = performance.now();
      for (const [key, expiry] of consumedTransitionsRef.current) {
        if (expiry <= now) consumedTransitionsRef.current.delete(key);
      }
      if (identity && (consumedTransitionsRef.current.get(identity) ?? 0) > now) return;
      if (consumedTransitionsRef.current.size >= 256) {
        const first = consumedTransitionsRef.current.keys().next().value;
        if (first !== undefined) consumedTransitionsRef.current.delete(first);
      }
      const eventKey = boardSessionKey({
        id: ev.sessionId,
        agentType: ev.agentType,
        windowIdentity: undefined,
        dshInstanceId: ev.dshInstanceId,
        windowCreation: ev.windowCreation,
        windowCreationKey: ev.windowCreationKey,
        pid: ev.pid,
      });
      // 先取当前快照，避免后续 commitData 改变 dataRef 后重复判断。
      const current = dataRef.current;
      const eventGeneration = windowGeneration(ev);
      if (identity && version !== null) {
        const target = transitionTarget(ev);
        if (
          !transitionVersions.accept(
            target,
            ev.agentType,
            version,
            pendingTransitionsRef.current.has(target)
          )
        )
          return;
      }
      const sameSidRows =
        current?.sessions.filter(
          (row) => row.agentType === "opencode" && row.id === ev.sessionId
        ) ?? [];
      // 已提供但无法无损验证、或旧事件对应多行时不归属提醒。
      if (
        ev.agentType === "opencode" &&
        (eventGeneration === null || (eventGeneration === undefined && sameSidRows.length > 1))
      ) {
        setNow(Date.now());
        return;
      }
      // 冻结代际匹配优先；匹配不到时兼容无 FILETIME 的旧快照/旧事件。
      const currentEventKey =
        current?.sessions.find(
          (session) =>
            session.agentType === ev.agentType &&
            session.id === ev.sessionId &&
            (ev.agentType !== "dsh" || ev.dshInstanceId === session.dshInstanceId) &&
            (ev.agentType !== "opencode" ||
              (ev.pid !== undefined &&
                session.pid === ev.pid &&
                typeof windowGeneration(ev) === "string" &&
                windowGeneration(session) === windowGeneration(ev)))
        ) ??
        current?.sessions.find(
          (session) =>
            session.agentType === ev.agentType &&
            session.id === ev.sessionId &&
            (ev.agentType !== "dsh" || ev.dshInstanceId === session.dshInstanceId) &&
            (ev.agentType !== "opencode" ||
              (windowGeneration(ev) === undefined &&
                windowGeneration(session) === undefined &&
                (ev.pid === undefined || session.pid === ev.pid)))
        );
      const resolvedEventKey = currentEventKey ? boardSessionKey(currentEventKey) : eventKey;
      if (identity && typeof eventGeneration === "string" && ev.pid !== undefined) {
        const pendingKey = transitionTarget(ev);
        const old = pendingTransitionsRef.current.get(pendingKey);
        if (old?.identity === identity && old.expires <= now) {
          pendingTransitionsRef.current.delete(pendingKey);
          consumedTransitionsRef.current.set(old.identity, now + 35_000);
          return;
        }
        if (
          old &&
          ((old.event.snapshotVersion ?? -1) < (version ?? -1) ||
            (currentEventKey && old.identity === identity))
        ) {
          pendingTransitionsRef.current.delete(pendingKey);
          consumedTransitionsRef.current.set(old.identity, now + 35_000);
        }
      }
      if (sameFullVersion && !currentEventKey) return;
      if (
        sameFullVersion &&
        currentEventKey &&
        (currentEventKey.status !== ev.to ||
          (ev.agentType === "opencode" &&
            sameSidRows.filter(
              (row) =>
                row.pid === ev.pid &&
                windowGeneration(row) === eventGeneration &&
                row.windowIdentity === undefined
            ).length !== 1))
      )
        return;
      if (
        identity &&
        !currentEventKey &&
        ev.agentType === "opencode" &&
        typeof eventGeneration === "string" &&
        ev.pid !== undefined &&
        Object.prototype.hasOwnProperty.call(STATUS_COLOR_KIND, ev.to)
      ) {
        const pendingKey = transitionTarget(ev);
        const old = pendingTransitionsRef.current.get(pendingKey);
        if (old?.identity === identity) return;
        if (!old || (old.event.snapshotVersion ?? -1) < (version ?? -1)) {
          if (!old && pendingTransitionsRef.current.size >= 64) {
            const first = pendingTransitionsRef.current.keys().next().value;
            if (first !== undefined) {
              const evicted = pendingTransitionsRef.current.get(first);
              pendingTransitionsRef.current.delete(first);
              if (evicted) consumedTransitionsRef.current.set(evicted.identity, evicted.expires);
            }
          }
          pendingTransitionsRef.current.set(pendingKey, {
            event: ev,
            expires: now + 35_000,
            identity,
          });
        }
      }
      // 归属只看**精确代际**（pid + 冻结创建时刻），绝不用「看板里存在同 SID 的
      // 原生卡」当判据——旧兜底会把合法的「同 SID 新终端」跃迁一并吞掉。
      //
      // 唯一保留的放弃条件：事件缺代际证据（旧事件）**且**看板里确有同 SID 的
      // 原生窗口卡——此时无法判定它属于窗口还是另一进程的裸终端，按「不猜」处理，
      // 交由全量快照对账。没有原生卡时（普通/其它工具/纯 B2 终端），旧事件照常生效。
      const hasNativeCardForSid =
        ev.agentType === "opencode" &&
        current?.sessions.some((s) => s.id === ev.sessionId && s.windowIdentity !== undefined) ===
          true;
      if (
        hasNativeCardForSid &&
        (ev.pid === undefined || typeof windowGeneration(ev) !== "string")
      ) {
        setNow(Date.now());
        return;
      }
      if (pendingArchivesRef.current.has(resolvedEventKey)) {
        setNow(Date.now());
        return;
      }
      // 命中会话才换数组引用；未命中（新会话 / 已消失 / 坏状态串）返回原引用，
      // setData 走引用相等短路零重渲染
      if (current && !sameFullVersion) {
        const remote = remoteDataRef.current ?? current;
        const sessions = applyTransition(remote.sessions, ev);
        if (sessions !== remote.sessions) {
          if (version !== null)
            appliedVersionRef.current = Math.max(appliedVersionRef.current ?? version, version);
          commitData({ ...remote, sessions }, false, false);
        }
      }
      // 未知会话的跃迁到达（体验批二）：新会话首拍（此前不在板上）或软归档隐藏
      // 会话的活动（隐藏卡片仍被 /sessions 过滤——无自动回归，重拉无害）——SSE
      // transition 只 patch 已知卡片（applyTransition 忽略未知 id），静默重拉一次
      // 全量把新卡片接进来。经 dataRef 读最新列表（handleTransition 稳定引用，
      // SSE 订阅不因 data 变化重连）
      if (!(
        dataRef.current?.sessions.some((x) => boardSessionKey(x) === resolvedEventKey) ?? false
      )) {
        const lifetime = boardLifetimeRef.current;
        const requestGeneration = responseGenerationRef.current;
        const dataRevision = dataRevisionRef.current;
        const epochAtRequest = currentPairingEpoch();
        const requestBoot = snapshotBootRef.current;
        void (async () => {
          try {
            const s = await fetchSessions<SessionsResponse>();
            if (lifetime !== boardLifetimeRef.current || !isPairingEpochCurrent(epochAtRequest))
              return;
            if (s === null) return invalidatePairing(epochAtRequest);
            if (
              requestGeneration === responseGenerationRef.current &&
              requestBoot === snapshotBootRef.current &&
              (dataRevision === dataRevisionRef.current ||
                isNewerSnapshot(s, requestBoot, appliedVersionRef.current))
            ) {
              // C04：未知会话补拉的全量快照同样过身份门（与首帧/tick 一致）。
              if (!acceptHostPayload(s)) return;
              commitData(s);
            }
          } catch {
            /* 静默：30s 对账 tick 兜底 */
          }
        })();
      }
      setNow(Date.now());
      // 未匹配的精确代际等待快照确认；原生卡不消费旧裸跃迁。
      if (
        ev.agentType === "opencode" &&
        (!currentEventKey || currentEventKey.windowIdentity !== undefined)
      )
        return;
      if (identity) consumedTransitionsRef.current.set(identity, now + 35_000);
      notifyTransition(ev);
    },
    [acceptHostPayload, commitData, notifyTransition, invalidatePairing, transitionVersions]
  );

  /** 卡片关闭/归档开关（体验批二，状态点左侧）：CLI=关闭终端（硬杀，进历史归档）；
   *  APP=软归档（任意状态可归档——叉不挑颜色；等同桌面端叉掉：删未读池行 +
   *  看板隐藏，不自动回归，可从历史页移回）。二次确认防误触；确认后乐观移除
   *  本地卡片（扫描/过滤 3s 内对齐；失败则卡片保留，扫描真相为准） */
  const refreshAfterArchiveActions = useCallback(
    (epochAtRequest: number) => {
      // F05 修复轮 2：后续刷新必须沿用**原归档操作开始**的 epoch；已过期不发起请求
      if (!isPairingEpochCurrent(epochAtRequest)) return;
      const lifetime = boardLifetimeRef.current;
      const requestGeneration = ++responseGenerationRef.current;
      const dataRevision = dataRevisionRef.current;
      const requestBoot = snapshotBootRef.current;
      startEventsRef.current();
      void (async () => {
        try {
          const snapshot = await fetchSessions<SessionsResponse>();
          if (!isPairingEpochCurrent(epochAtRequest)) return; // 旧配对迟到响应
          if (lifetime !== boardLifetimeRef.current) return;
          if (snapshot === null) return invalidatePairing(epochAtRequest);
          if (
            requestGeneration !== responseGenerationRef.current ||
            requestBoot !== snapshotBootRef.current ||
            (dataRevision !== dataRevisionRef.current &&
              !isNewerSnapshot(snapshot, requestBoot, appliedVersionRef.current))
          ) {
            return;
          }
          // C04：未知会话补拉的全量快照同样过身份门。
          if (!acceptHostPayload(snapshot)) return;
          notifyPairedOnce();
          commitData(snapshot, true);
        } catch {
          if (
            isPairingEpochCurrent(epochAtRequest) &&
            requestGeneration === responseGenerationRef.current &&
            requestBoot === snapshotBootRef.current &&
            dataRevision === dataRevisionRef.current
          )
            setLoadError(true);
        }
      })();
    },
    [acceptHostPayload, commitData, notifyPairedOnce, invalidatePairing]
  );

  const finishArchiveAction = useCallback(
    (token: symbol, epochAtStart: number) => {
      if (!activeArchiveTokensRef.current.delete(token)) return;
      if (activeArchiveTokensRef.current.size === 0 && isPairingEpochCurrent(epochAtStart)) {
        refreshAfterArchiveActions(epochAtStart);
      }
    },
    [refreshAfterArchiveActions]
  );

  const handleCardClose = useCallback(
    (s: Session) => {
      const expectedHostId = currentConfirmedHostId();
      const epochAtStart = currentPairingEpoch();
      if (!hostLoadedRef.current || !expectedHostId || hostConflictRef.current) return;
      if (s.windowIdentity !== undefined) return;
      const isCli = s.form === "cli";
      const msg = isCli
        ? i18n.t("mobile.board.confirmCloseCli")
        : i18n.t("mobile.board.confirmArchiveApp");
      if (!window.confirm(msg)) return;
      if (
        hostConflictRef.current ||
        !isPairingEpochCurrent(epochAtStart) ||
        currentConfirmedHostId() !== expectedHostId
      )
        return;
      // 确认前冻结的配对代际用于后续请求和回执。
      if (isCli) {
        const closeBoot = snapshotBootRef.current;
        const closeGeneration = responseGenerationRef.current;
        void closeSession(s.id, {
          expectedHostId,
          agentType: s.agentType,
          instanceId: s.dshInstanceId,
        })
          .then(() => {
            if (
              !isPairingEpochCurrent(epochAtStart) ||
              closeBoot !== snapshotBootRef.current ||
              closeGeneration !== responseGenerationRef.current
            )
              return;
            responseGenerationRef.current += 1;
            const current = remoteDataRef.current ?? dataRef.current;
            if (!current) return;
            const remaining = current.sessions.filter(
              (item) => boardSessionKey(item) !== boardSessionKey(s)
            );
            commitData(
              {
                ...current,
                sessions: remaining,
                totalCount: Math.max(
                  0,
                  current.totalCount - (remaining.length < current.sessions.length ? 1 : 0)
                ),
                waitingCount: Math.max(
                  0,
                  current.waitingCount -
                    (remaining.length < current.sessions.length && s.status === "waiting" ? 1 : 0)
                ),
              },
              false,
              false
            );
          })
          .catch(() => {});
        return;
      }

      const key = boardSessionKey(s);
      const token = Symbol("mobile-archive");
      pendingArchivesRef.current.set(key, { owner: token, confirmed: false });
      responseGenerationRef.current += 1;
      activeArchiveTokensRef.current.add(token);
      if (activeArchiveTokensRef.current.size === 1) stopEventsRef.current();
      const current = remoteDataRef.current ?? dataRef.current;
      if (current) commitData(current, false, false, true);

      void (async () => {
        try {
          await hideSession(s.id, {
            expectedHostId,
            agentType: s.agentType,
            instanceId: s.dshInstanceId,
          });
          if (!isPairingEpochCurrent(epochAtStart)) return;
          const pending = pendingArchivesRef.current.get(key);
          if (pending?.owner === token) {
            pending.confirmed = true;
            responseGenerationRef.current += 1;
          }
        } catch {
          if (!isPairingEpochCurrent(epochAtStart)) return;
          const pending = pendingArchivesRef.current.get(key);
          if (pending?.owner === token) {
            pendingArchivesRef.current.delete(key);
            responseGenerationRef.current += 1;
            const latest = remoteDataRef.current;
            if (latest) commitData(latest, false, false, true);
          }
        } finally {
          finishArchiveAction(token, epochAtStart);
        }
      })();
    },
    [commitData, finishArchiveAction]
  );

  const tick = useCallback(async () => {
    if (inFlightRef.current) return;
    const controller = new AbortController();
    inFlightRef.current = controller;
    const timeout = setTimeout(() => {
      controller.abort();
      if (inFlightRef.current === controller) inFlightRef.current = null;
    }, 15_000);
    const requestGeneration = responseGenerationRef.current;
    const dataRevision = dataRevisionRef.current;
    const epochAtRequest = currentPairingEpoch();
    const requestBoot = snapshotBootRef.current;
    try {
      const s = await fetchSessions<SessionsResponse>(controller.signal);
      if (!isPairingEpochCurrent(epochAtRequest)) return; // 旧配对迟到响应
      if (controller.signal.aborted) return;
      if (s === null) return invalidatePairing(epochAtRequest);
      if (
        requestGeneration !== responseGenerationRef.current ||
        (requestBoot !== snapshotBootRef.current && requestBoot !== null) ||
        (dataRevision !== dataRevisionRef.current &&
          !isNewerSnapshot(s, requestBoot, appliedVersionRef.current))
      )
        return;
      // C04：REST 列表与 SSE 同门——身份未对齐先暂存，不覆盖当前主机视图。
      if (!acceptHostPayload(s)) return;
      notifyPairedOnce();
      commitData(s, true);
    } catch {
      // 迟到错误不得覆盖更新后的有效快照。
      if (
        isPairingEpochCurrent(epochAtRequest) &&
        requestGeneration === responseGenerationRef.current &&
        requestBoot === snapshotBootRef.current &&
        dataRevision === dataRevisionRef.current
      )
        setLoadError(true);
    } finally {
      clearTimeout(timeout);
      if (inFlightRef.current === controller) inFlightRef.current = null;
    }
  }, [acceptHostPayload, commitData, notifyPairedOnce, invalidatePairing]);

  // SSE 主通道（M3 Task 6）+ 30s 低频对账（评审修复 R1）：挂载即连，卸载即断（→ 服务端
  // Receiver 归零 → watcher 停扫，Task 5 守卫闭环）。connectEvents 的回调全部是稳定引用
  // （useCallback 空依赖链路 + setXxx），tick 亦稳定（App 侧 onPaired/onUnpaired 为
  // useCallback 常量），本 effect 只随组件生命周期跑一次
  useEffect(() => {
    let alive = true;
    const stopEvents = () => {
      eventGenerationRef.current += 1;
      eventStopRef.current?.();
      eventStopRef.current = null;
    };
    const startEvents = () => {
      if (!alive || degradedRef.current || activeArchiveTokensRef.current.size > 0) return;
      if (eventStopRef.current) return;
      const generation = ++eventGenerationRef.current;
      let epochAtConnection = currentPairingEpoch();
      syncInitialEventEpochRef.current = () => {
        if (generation === eventGenerationRef.current) epochAtConnection = currentPairingEpoch();
      };
      const receiveSnapshot = (snapshot: SessionsResponse, source: "sse" | "refresh") => {
        if (generation !== eventGenerationRef.current || !isPairingEpochCurrent(epochAtConnection))
          return;
        handleSnapshot(snapshot, source);
        // 首拍可能触发 null→paired 的合法代际推进；连接仍属这次新配对，
        // 后续事件跟随刚确认的代际。A→B 则会在上面的检查直接丢弃。
        epochAtConnection = currentPairingEpoch();
      };
      eventStopRef.current = connectEvents(
        (snapshot) => receiveSnapshot(snapshot, "sse"),
        (event) => {
          if (
            generation !== eventGenerationRef.current ||
            !isPairingEpochCurrent(epochAtConnection)
          )
            return;
          handleTransition(event);
        },
        () => {
          if (
            generation !== eventGenerationRef.current ||
            !isPairingEpochCurrent(epochAtConnection)
          )
            return;
          degradedRef.current = true;
          setDegraded(true);
        },
        (snapshot) => receiveSnapshot(snapshot, "refresh")
      );
    };
    stopEventsRef.current = stopEvents;
    startEventsRef.current = startEvents;
    startEvents();
    // 30s 低频对账：原窗变化之外的新会话仍可能没有跃迁或全帧，用低频 tick 全量拉取兜底；in-flight 守卫 / 403→onUnpaired / 错误横幅语义
    // 由 tick 单点保留。降级后本 interval 与 3s 轮询并存无害（tick 幂等 + in-flight 守卫
    // 防重叠），不为此引入 degraded 分支——那会让本 effect 重跑、SSE 重连，得不偿失
    const reconcile = setInterval(() => void tick(), RECONCILE_MS);
    return () => {
      alive = false;
      clearInterval(reconcile);
      stopEvents(); // 既有 close 逻辑原样保留（stopped 闩 + 关连接 + 清重连定时器）
      if (startEventsRef.current === startEvents) startEventsRef.current = () => {};
      if (stopEventsRef.current === stopEvents) stopEventsRef.current = () => {};
    };
  }, [handleSnapshot, handleTransition, tick]);

  // 降级轮询（仅在 SSE 连续 2 次失败后启用）：复用既有 tick（in-flight 守卫、
  // 403→onUnpaired、错误横幅语义单点保留）。SSE 模式（未降级）下本 effect 不装定时器，
  // 数据全由事件流驱动
  useEffect(() => {
    if (!degraded) return;
    void tick(); // 降级即刻补一拍：断流期间可能已有状态变化，不等 3s
    const id = setInterval(() => void tick(), POLL_MS);
    return () => clearInterval(id);
  }, [degraded, tick]);

  // 基准时钟走动：SSE 模式下没有每拍拉取，相对时长仍须随时间前进
  useEffect(() => {
    const id = setInterval(() => setNow(Date.now()), CLOCK_MS);
    return () => clearInterval(id);
  }, []);

  // T1 活状态流：数据任何一拍更新都上报宿主（回调引用稳定，App 内 useCallback）。
  // data 引用变化才触发；详情页打开时 Board 仍在挂载（仅视觉隐藏），这条链路
  // 就是 selected 活同步的唯一数据源——不新增任何轮询
  useEffect(() => {
    if (data !== null) onSessionsChanged?.(data.sessions);
  }, [data, onSessionsChanged]);

  // 横幅定时器清理（卸载）：防离页后 setState 警告与定时器泄漏
  useEffect(() => {
    const timers = bannerTimers.current;
    return () => {
      for (const t of timers.values()) clearTimeout(t);
      timers.clear();
    };
  }, []);

  // 品牌行数据：挂载时拉 /host（host 信息运行期不变）；F05 修复轮 1 增加有限
  // 自动重试（HOST_FETCH_ATTEMPTS 次）+ 耗尽后的显式重试入口——主机身份不可确认
  // 时 App 会保守禁止打开会话/历史，一次网络抖动不得让整次挂载永久不可用。
  // enabledTools（P8d 受管名单）与 installedTools（P1-9 安装探测）随同一载荷更新。
  // 三终端语言自适应：同一载荷的 C-4 两字段（desktopLanguage / manualLanguage）在
  // 此做**连接时语言重评估**（手动记录 > 桌面当前 > 浏览器兜底，U2 连接时跟随）；
  // fetchConnectPayload 在请求发出时钉住代数——在途期间用户手动切换的话，迟到的
  // 响应属过期账面，重评估整体忽略（I1：不得回翻刚做的手动选择）。
  // 拉取失败（403/网络）不调重评估——启动时的浏览器归流语言继续生效（M2 fail-open）。
  // 身份门：payload.host 必须 name/platform 非空才上报；否则按失败重试（不猜指纹）。
  useEffect(() => {
    let alive = true;
    let retryTimer: ReturnType<typeof setTimeout> | null = null;
    let requestTimer: ReturnType<typeof setTimeout> | null = null;
    let requestController: AbortController | null = null;
    const clearRequest = () => {
      if (requestTimer !== null) {
        clearTimeout(requestTimer);
        requestTimer = null;
      }
      requestController = null;
    };
    const scheduleRetry = (remaining: number) => {
      if (!alive) return;
      if (remaining <= 1) {
        setHostFailed(true);
        return;
      }
      retryTimer = setTimeout(() => {
        retryTimer = null;
        attempt(remaining - 1);
      }, HOST_RETRY_DELAY_MS);
    };
    const attempt = (remaining: number) => {
      const epochAtRequest = currentPairingEpoch();
      const conflictRevision = hostConflictRevisionRef.current;
      setHostFailed(false);
      // F05 修复轮 2：每次请求都有应用层超时/取消；挂起超时同样消耗一次重试
      const controller = new AbortController();
      requestController = controller;
      requestTimer = setTimeout(() => controller.abort(), HOST_FETCH_TIMEOUT_MS);
      void fetchConnectPayload<HostPayload>(controller.signal)
        .then(({ generation, payload }) => {
          clearRequest();
          if (!alive || pairingInvalidatedRef.current || !isPairingEpochCurrent(epochAtRequest))
            return;
          // 403（payload=null）或 host 字段缺失/空串：本次不确认身份，进入重试
          if (payload === null || !isValidHostIdentity(payload.host)) {
            scheduleRetry(remaining);
            return;
          }
          if (
            conflictRevision !== hostConflictRevisionRef.current &&
            (hostLoadedRef.current ||
              (pendingHostDataRef.current !== null &&
                pendingHostDataRef.current.hostId !== payload.host.hostId))
          ) {
            attempt(remaining);
            return;
          }
          applyConnectLanguage(payload, generation);
          setEnabledTools(new Set(payload.enabledTools));
          // 缺字段（旧版后端）透传 null——「不猜」契约：null = 名单未知（四工具全可
          // 点），不得当空集（会误显全灰「未安装」）
          setInstalledTools(payload.installedTools ? new Set(payload.installedTools) : null);
          setHost(payload.host);
          setHostFailed(false);
          // C04 / R05：把已确认的稳定 hostId 记到 api 层单点缓存——此后
          // session-send / queue-jump 等确认类请求会自动带上 `expectedHostId`，
          // 同 origin 换主机后旧页面的在途确认会被后端 fail-closed。
          rememberConfirmedHostId(payload.host?.hostId);
          // T04 偏好装载：只读当前主机自己的槽位（每指纹一条记录）。装载时合并
          // /host 到达前用户的早动作——host 晚到不得吞掉刚切的排序/密度/置顶。
          const fingerprint = boardHostFingerprint(payload.host);
          // **C04 / R05**：指纹为空 = 身份未确认（宿主缺 `hostId`，通常是 DB 持久化
          // 失败）。此时：只读展示照常（host 已 set），但**不写偏好、不认强身份**。
          // 这是后端故意下发的 fail-closed 信号，前端不得用 name|platform 补位。
          if (fingerprint === "") {
            rememberConfirmedHostId(null);
            onHostIdentityRef.current?.(null);
            preferenceFingerprintRef.current = null;
            persistFingerprintRef.current = null;
            // C04：/host 已 200（设备已配对）但宿主身份缺失——必须让看板外壳
            // 出现以显示 hostFailed 重试横幅；否则 App 停在 probing 转圈、PIN
            // 表单也不可见，成为无出口死胡同。强身份仍未确认，写面继续由
            // onHostIdentity(null) 与后端 hostId 门冻结。
            notifyPairedOnce();
            setHostFailed(true);
            return;
          }
          // F05：主机身份到达 → App 切到「origin + 指纹」的隔离 scope；必须在
          // 装载偏好之前上报（App 据此决定远程偏好 scope 是否允许读旧槽位）
          onHostIdentityRef.current?.(fingerprint);
          preferenceFingerprintRef.current = fingerprint;
          hostConflictRef.current = false;
          // C06：新主机确认即清旧主机的保存失败提示（失败按 host 归属）。
          setPrefsSaveError(false);
          // C04：身份确认后消费等待中的快照（hostId 必须与本次确认一致；否则丢弃）。
          const pendingHostData = pendingHostDataRef.current;
          pendingHostDataRef.current = null;
          if (pendingHostData !== null && pendingHostData.hostId === payload.host?.hostId) {
            commitData(pendingHostData, true, true, false, pendingHostSourceRef.current);
            // C04：暂存快照被消费也必须推进 paired——否则首帧先于 /host 时
            // App 会停在 probing，直到 30s 对账 tick 才翻转。
            notifyPairedOnce();
          }
          // A→B 复核时旧 SSE 已被关闭；在已核对的新 host 上重新建立事件通道。
          startEventsRef.current?.();
          // F08：偏好只装载/重放一次——重复 /host 回执（重试成功等）不再回写磁盘记录，
          // 避免覆盖装载后已提交（并已落盘）的新动作。
          if (!hostLoadedRef.current) {
            // 先用同步派生缓存/旧视图装载（保持首帧与早动作时序）；IDB 权威读在
            // 后台完成后再按 token 单调补齐（首次派生缓存缺失时即依赖此异步读）。
            const loaded = loadBoardPreferences(fingerprint);
            viewTokenRef.current =
              loaded.height !== undefined && loaded.clock !== undefined
                ? { height: loaded.height, clock: loaded.clock }
                : null;
            failedOperationsRef.current = [];
            saveGenerationRef.current += 1;
            localPreferenceSeqRef.current = 0;
            latestReceiptRef.current = null;
            pendingSaveCountRef.current = 0;
            refreshDeferredRef.current = false;
            const early = preferencesRef.current;
            const earlyFields = earlyPreferenceFieldsRef.current;
            const earlyOps = earlyOpsRef.current;
            const hadEarlyActions = earlyFields.size > 0 || earlyOps.length > 0;
            // F08：以磁盘记录为底。排序/密度是单值字段 → 早改值直接覆盖；置顶按
            // 目标态 set/delete、组序按动作时方位插入，逐条按发生顺序重放
            //（整字段快照会吞掉磁盘里的其它置顶/组序）。
            let merged: BoardPreferences = {
              ...loaded.preferences,
              view: {
                sort: earlyFields.has("sort") ? early.view.sort : loaded.preferences.view.sort,
                density: earlyFields.has("density")
                  ? early.view.density
                  : loaded.preferences.view.density,
              },
            };
            for (const op of earlyOps) {
              if (op.kind === "pin") {
                const pinned = { ...merged.pinned };
                if (op.pinned) pinned[op.key] = op.at;
                else delete pinned[op.key];
                merged = { ...merged, pinned };
              } else {
                merged = {
                  ...merged,
                  projectOrder: moveProjectGroupRelativeTo(
                    merged.projectOrder,
                    op.visibleProjectPaths,
                    op.movedPath,
                    op.targetPath,
                    op.before
                  ),
                };
              }
            }
            const earlyWrites: BoardPreferenceOperation[] = [];
            if (earlyFields.has("sort"))
              earlyWrites.push({ kind: "view", field: "sort", value: early.view.sort });
            if (earlyFields.has("density"))
              earlyWrites.push({ kind: "view", field: "density", value: early.view.density });
            earlyWrites.push(...earlyOps);
            hostLoadedRef.current = true;
            earlyFields.clear();
            earlyOpsRef.current = [];
            persistFingerprintRef.current = loaded.canPersist ? fingerprint : null;
            preferencesRef.current = merged;
            setPreferences(merged);
            // 早动作同样逐操作合并；即使另一标签页刚写过，也不得全量覆盖。
            if (hadEarlyActions && loaded.canPersist) {
              for (const operation of earlyWrites) {
                // C06：早动作失败同样按保存发起时的 host 指纹归属。
                trackPreferenceSave(fingerprint, operation);
              }
            }
            if (!hadEarlyActions) {
              const seqAtLoad = localPreferenceSeqRef.current;
              const generationAtLoad = saveGenerationRef.current;
              void loadBoardPreferencesFromAuthority(fingerprint).then((authority) => {
                if (
                  !alive ||
                  pairingInvalidatedRef.current ||
                  !isPairingEpochCurrent(epochAtRequest) ||
                  saveGenerationRef.current !== generationAtLoad ||
                  preferenceFingerprintRef.current !== fingerprint ||
                  hostConflictRef.current ||
                  localPreferenceSeqRef.current !== seqAtLoad ||
                  pendingSaveCountRef.current > 0
                ) {
                  return;
                }
                if (
                  authority?.canPersist &&
                  authority.height !== undefined &&
                  authority.clock !== undefined
                ) {
                  persistFingerprintRef.current = fingerprint;
                  applyAuthoritativePreferences(
                    fingerprint,
                    authority.preferences,
                    authority.height,
                    authority.clock,
                    { allowZeroHeight: true }
                  );
                }
              });
            }
          }
        })
        .catch(() => {
          clearRequest();
          // 网络异常/超时取消：进入有限重试；耗尽后显示原因 + 显式重试入口
          if (alive) scheduleRetry(remaining);
        });
    };
    attempt(HOST_FETCH_ATTEMPTS);
    return () => {
      alive = false;
      if (retryTimer !== null) clearTimeout(retryTimer);
      if (requestTimer !== null) clearTimeout(requestTimer);
      requestController?.abort();
      requestController = null;
    };
  }, [
    hostRetryNonce,
    commitData,
    notifyPairedOnce,
    trackPreferenceSave,
    applyAuthoritativePreferences,
  ]);

  // R05：配对 cookie 在同一 origin 换宿主后仍可能有效。低频复核稳定 hostId；
  // 发现 A→B 时先关闭旧核对面板，再走既有 host 装载链，让 App 推进配对代际、
  // 清理选中/草稿/偏好。单飞 + 请求时代际门保证旧 GET 不会把新主机回写成 A。
  useEffect(() => {
    if (host === null) return;
    let alive = true;
    let inFlight = false;
    let recheckPending = false;
    const revalidate = async () => {
      if (inFlight) {
        recheckPending = true;
        return;
      }
      inFlight = true;
      const epochAtStart = currentPairingEpoch();
      const conflictRevision = hostConflictRevisionRef.current;
      try {
        const payload = await fetchHost();
        if (
          !alive ||
          !isPairingEpochCurrent(epochAtStart) ||
          conflictRevision !== hostConflictRevisionRef.current
        )
          return;
        if (payload === null || !isValidHostIdentity(payload.host)) return;
        const prevId = boardHostFingerprint(host);
        const nextId = boardHostFingerprint(payload.host);
        // **C04 / R05 相等性铁律**：只有「双方都已确认且相同」才算同一台主机。
        // `"" === ""` 永不判同机——两个未确认身份不能互相背书。
        if (prevId !== "" && nextId === prevId) {
          pendingHostDataRef.current = null;
          hostConflictRef.current = false;
          return;
        }
        // 双方都未确认（旧后端无 hostId / 宿主 DB 故障）：不是换机；保持现有数据
        // 与 SSE，不得每 30s 清板停流（旧后端兼容面）。
        if (prevId === "" && nextId === "") return;
        // 同主机已确认 → 身份退化（宿主 DB 故障）：作废旧身份，不进换机重置链
        // （`onHostIdentity(null)` 自己会清）。
        if (prevId !== "" && nextId === "") {
          stopEventsRef.current?.();
          onHostIdentityRef.current?.(null);
          rememberConfirmedHostId(null);
          preferenceFingerprintRef.current = null;
          persistFingerprintRef.current = null;
          pendingHostDataRef.current = null;
          resetSnapshotHost();
          dataRef.current = null;
          dataRevisionRef.current += 1;
          setData(null);
          setPrefsSaveError(false);
          // C06：身份退化按「重新装载偏好」处理；否则 /host 恢复成功后
          // hostLoadedRef 仍为 true，persistFingerprint 永不再赋值，偏好从此
          // 不再落盘（且不会显示失败）。
          hostLoadedRef.current = false;
          earlyPreferenceFieldsRef.current.clear();
          earlyOpsRef.current = [];
          setHost(null);
          setHostRetryNonce((nonce) => nonce + 1);
          return;
        }
        // 已经拿到可信 B 载荷：立即推进 App 代际，不能等第二次 GET。
        stopEventsRef.current?.();
        onHostIdentityRef.current?.(nextId === "" ? null : nextId);
        // C06：换机清空旧主机的偏好保存失败提示。
        setPrefsSaveError(false);
        // 只保留属于刚确认主机的暂存快照，旧主机事实不可带入。
        if (pendingHostDataRef.current?.hostId !== payload.host?.hostId) {
          pendingHostDataRef.current = null;
        }
        // C04：归档隐藏与在途归档 token 同属旧主机事实；不清会让 B 的同 id
        // 卡片被隐藏，且 A 的在途 token 会阻止为 B 建立 SSE。
        resetSnapshotHost();
        dataRef.current = null;
        dataRevisionRef.current += 1;
        setData(null);
        setCreateOpen(false);
        setCreateActive(false);
        hostLoadedRef.current = false;
        earlyPreferenceFieldsRef.current.clear();
        earlyOpsRef.current = [];
        preferenceFingerprintRef.current = null;
        persistFingerprintRef.current = null;
        setHost(null);
        setHostRetryNonce((nonce) => nonce + 1);
      } catch {
        // 既有的看板数据通道继续工作；下一轮再核对，不把网络抖动误判成换绑。
      } finally {
        inFlight = false;
        if (alive && recheckPending) {
          recheckPending = false;
          void revalidate();
        }
      }
    };
    // C04：未对齐快照/REST 到达时立即复核身份，而不是等 30s 轮询。
    hostRecheckRef.current = () => void revalidate();
    const timer = setInterval(() => void revalidate(), RECONCILE_MS);
    return () => {
      alive = false;
      hostRecheckRef.current = null;
      clearInterval(timer);
    };
  }, [host, setCreateActive, resetSnapshotHost]);

  // T03/T04 投影：工具过滤（既有）→ 排序/分组/置顶纯函数。排序/密度/置顶/组序切换
  // 只重算这份内存视图，不改 lastActivityAt、不重建会话数组语义、不触发任何网络读取。
  const filteredSessions = data ? filterByAgent(data.sessions, filter) : [];
  // 投影不读 i18n：文案由 Board 按当前语言传入（语言切换触发重渲染 → 重新投影）
  const boardView = projectBoardView(
    filteredSessions,
    preferences.view,
    {
      ungrouped: i18n.t("mobile.board.ungrouped"),
    },
    { pinned: preferences.pinned, projectOrder: preferences.projectOrder }
  );
  // 当前可见项目组（项目排序用；键盘上移/下移与拖拽都以可见邻居为目标，
  // 保存过但被筛选隐藏的组由 moveProjectGroupTo 保留原槽位）
  const visibleProjectPaths = boardView.sections.flatMap((section) =>
    section.projectPath === null ? [] : [section.projectPath]
  );

  /** 排序/密度切换：两项互不影响，任一改动都即时落偏好（宿主已知时）。 */
  const updateView = (patch: Partial<BoardViewMode>) => {
    const operations: BoardPreferenceOperation[] = [];
    if (patch.sort !== undefined)
      operations.push({ kind: "view", field: "sort", value: patch.sort });
    if (patch.density !== undefined)
      operations.push({ kind: "view", field: "density", value: patch.density });
    commitPreferences(
      Object.keys(patch) as PreferenceField[],
      (prev) => ({
        ...prev,
        view: { ...prev.view, ...patch },
      }),
      undefined,
      operations
    );
  };

  /** 置顶开关：置顶时刻只在用户动作时取；活动/状态跃迁不刷新它。
   *  F08：同一时刻入 early-op 日志（记录动作后的目标态）——/host 晚到时以磁盘记录为底
   *  按目标态 set/delete，不按磁盘状态取反。
   *  useCallback 包裹：事件回调链中的取时动作不能让 react-hooks/purity 误判为渲染期调用。 */
  const togglePin = useCallback(
    (session: Session) => {
      const at = Date.now();
      const key = sessionIdentityKey(session);
      const pinned = !isSessionPinned(preferencesRef.current.pinned, session);
      const operation: EarlyPreferenceOp = { kind: "pin", key, pinned, at };
      commitPreferences(
        ["pinned"],
        (prev) => ({
          ...prev,
          pinned: togglePinnedSession(prev.pinned, session, at),
        }),
        [operation],
        [operation]
      );
    },
    [commitPreferences]
  );

  /** 项目整组移动：把 moved 放到 target 的槽位；未显示组保持相对顺序。
   *  拖拽回调（window 监听）经 ref 取最新实现，避免可见组数组每次渲染换引用
   *  导致监听器反复重建（React Compiler 也不保留对该闭包的 memoization）。
   *  F08：动作时的可见组顺序与目标方位（before）随 op 记录；/host 晚到后先以
   *  磁盘组序为底补入可见缺失组，再按方位重放，不按合并后下标推断方向。 */
  const moveProjectGroupRef = useRef<(movedPath: string, targetPath: string) => void>(() => {});
  const moveProjectGroup = (movedPath: string, targetPath: string) => {
    const visiblePaths = [...visibleProjectPaths];
    const from = visiblePaths.indexOf(movedPath);
    const to = visiblePaths.indexOf(targetPath);
    const before = from !== -1 && to !== -1 && from !== to ? from > to : null;
    const operation: EarlyPreferenceOp | undefined =
      before === null
        ? undefined
        : {
            kind: "moveProject",
            movedPath,
            targetPath,
            before,
            visibleProjectPaths: visiblePaths,
          };
    const operations = operation === undefined ? undefined : [operation];
    commitPreferences(
      ["projectOrder"],
      (prev) => ({
        ...prev,
        projectOrder: moveProjectGroupTo(prev.projectOrder, visiblePaths, movedPath, targetPath),
      }),
      operations,
      operations
    );
  };
  useEffect(() => {
    moveProjectGroupRef.current = moveProjectGroup;
  });

  /** 结束拖拽：commit=true（仅 pointerup）才提交组序；取消路径只清拖拽态。
   *  先清 ref 再释放捕获——releasePointerCapture 可能同步触发 lostpointercapture，
   *  此时取消回调必须已是 no-op。 */
  const endProjectDrag = useCallback((commit: boolean) => {
    const drag = projectDragRef.current;
    if (!drag) return;
    projectDragRef.current = null;
    setProjectDrag(null);
    if (drag.pointerId !== null && drag.handle) {
      try {
        drag.handle.releasePointerCapture?.(drag.pointerId);
      } catch {
        /* 浏览器已释放捕获：忽略 */
      }
    }
    if (commit && drag.targetPath !== null) {
      moveProjectGroupRef.current(drag.path, drag.targetPath);
    }
  }, []);

  // 指针拖拽（鼠标 + 触屏）：拖动期间监听 window；目标组用 elementFromPoint 判定
  // （触屏指针被隐式捕获在把手上，pointerenter 不可靠）。只有 pointerup 提交一次组序；
  // pointercancel / lostpointercapture / window blur / 鼠标按键提前松开都只取消，
  // 防止窗口外松手后残留的 dragRef 被后续 pointerup 误提交。
  useEffect(() => {
    const onMove = (event: PointerEvent) => {
      const drag = projectDragRef.current;
      if (!drag) return;
      // 鼠标按键已在窗口外/窗口失焦时松开（buttons=0）→ 取消，绝不提交
      if (event.pointerType === "mouse" && event.buttons === 0) {
        endProjectDrag(false);
        return;
      }
      if (typeof document.elementFromPoint !== "function") return;
      const element = document.elementFromPoint(event.clientX, event.clientY);
      const group = element?.closest?.("[data-project-path]") as HTMLElement | null;
      const path = group?.dataset.projectPath;
      if (!path || path === drag.path || path === drag.targetPath) return;
      drag.targetPath = path;
      setProjectDrag({ path: drag.path, targetPath: path });
    };
    const finish = () => endProjectDrag(true);
    const cancel = () => endProjectDrag(false);
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", finish);
    window.addEventListener("pointercancel", cancel);
    window.addEventListener("blur", cancel);
    return () => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", finish);
      window.removeEventListener("pointercancel", cancel);
      window.removeEventListener("blur", cancel);
    };
  }, [endProjectDrag]);
  // 语言按钮可达名/悬浮提示（g4）：描述「点下去切到什么」的动作（随当前语言翻转），
  // 文案出自 mobile.language.* 双语键；当前语言另有按钮内短码可见
  const langToggleLabel = i18n.t(
    lang === "zh" ? "mobile.language.toggleToEn" : "mobile.language.toggleToZh"
  );
  // 品牌点缀方式（外观配置器，spec §5）：edge/top/tint/none；无配置 → edge。
  // 只订阅 UiConfig revision：accent-only 晚到也刷新本组件，不重建 App/工作区。
  useSyncExternalStore(subscribeUiConfig, currentUiConfigRevision, currentUiConfigRevision);
  const accent = currentAccent();
  // chips 选中/未选中的两态类（全部钮与工具钮共用同一套口径）
  const chipCls = (on: boolean) =>
    `inline-flex min-h-8 shrink-0 items-center rounded-full px-3 text-xs ${
      on
        ? "bg-[var(--btnp)] font-medium text-[var(--btnpt)]"
        : "border border-[var(--cb)] bg-[var(--cbg)] text-[var(--mut)]"
    }`;
  // 过滤后无卡但总量不为 0 时，提示归因于过滤条件而非"真的没会话"
  const filteredOut = data !== null && data.totalCount > 0 && filteredSessions.length === 0;

  const toggleProjectCollapsed = (key: string) => {
    setCollapsedProjects((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };

  // P8d/P8e chips 集合（竞态收敛）：
  // - host 未到（enabledTools=null）→ 只有「全部」（不猜全量八工具）
  // - host 已到 → 「全部」 + filterEnabledTools(有卡工具 ∩ 受管)，
  //   再按各工具最新会话活跃时间降序（「全部」恒首位不参与排序）
  // 有卡工具集合从当前 sessions 推导（Set 去重；交集元素本就来自 AgentType 会话字段，
  // filterEnabledTools 的 string[] 签名在此收窄回 AgentType）；再走活跃排序
  const cardTools: AgentType[] = enabledTools
    ? (filterEnabledTools(
        [...new Set(data?.sessions.map((s) => s.agentType) ?? [])],
        enabledTools
      ) as AgentType[])
    : [];
  const sortedCardTools = sortChipsByActivity(cardTools, data?.sessions ?? []);

  // P8d filter 残留回落（Minor ⑤）：chips 集合随会话收敛，先前选中的工具可能整体消失
  // （卡全结束）。残留 filter 会让看板停在空列表且无对应 chip 可取消高亮 ⇒ 回落「全部」。
  // 依赖签名串做成员判断（工具 id 无逗号，split 为其精确逆运算），避免依赖数组身份
  // 导致每拍空转；用 effect 而非渲染期 setState（react-hooks/purity）
  const chipsSignature = sortedCardTools.join(",");
  useEffect(() => {
    if (filter === "all") return;
    if (!chipsSignature.split(",").includes(filter)) setFilter("all");
  }, [chipsSignature, filter]);

  // P8e 溢出测量（fix round 1 重写，Critical）：判据 = 内容自然高度 > 折叠高度上限。
  // 关键机理：容器在「未裁剪」时 scrollHeight 即内容自然高度；折叠后虽有 max-height 裁剪，
  // scrollHeight 仍报告内容自然高度（真实浏览器实测：自然 96 / 裁剪后仍 96，clientHeight 才降为
  // 36）——因此该判据在两种状态下给出同一答案，无循环依赖，折叠→展开→再折叠稳定。
  // 旧实现用 nowrap+overflow-hidden 无固定高度：scrollHeight === clientHeight 恒等，
  // 判定恒 false（评审实测 101/101），折叠加按钮形同虚设。
  // 测量时机：useLayoutEffect（首帧布局后同步，免闪烁）+ resize + chips 集合签名变化
  // （host 晚到使集合从 1 收敛为 N；签名而非裸数量——同数量不同集合也要重测，Minor ④）
  const chipsRowRef = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    const measure = () => {
      const el = chipsRowRef.current;
      if (!el) return;
      setChipsOverflow(el.scrollHeight > CHIPS_COLLAPSED_HEIGHT);
    };
    measure();
    window.addEventListener("resize", measure);
    return () => window.removeEventListener("resize", measure);
  }, [chipsSignature]);

  // ==== T03 会话呈现：完整卡片（原四行）与紧凑一行，共用状态/未读/操作入口 ====
  const multiWindowIds = openCodeMultiWindowIds(filteredSessions);
  const windowLabel = (s: Session) =>
    hasOpenCodeWindowPid(s) && (!s.lastActivityAt || multiWindowIds.has(s.id))
      ? i18n.t("mobile.status.windowLabel", { pid: s.pid })
      : "";
  const sessionTitle = (s: Session) =>
    displaySessionTitle(s, i18n.t) ?? i18n.t("mobile.board.untitled");
  const windowStatusLabel = (s: Session) =>
    i18n.t(
      s.windowDisconnected
        ? "sessions.disconnected"
        : unknownWindow(s)
          ? "mobile.status.windowUnknown"
          : STATUS_LABEL_KEYS[s.status]
    );
  const statusText = (s: Session) =>
    `${windowStatusLabel(s)}${s.unread ? i18n.t("mobile.board.unreadSuffix") : ""}`;
  const accessibleTitle = (s: Session) =>
    [sessionTitle(s), windowLabel(s)].filter(Boolean).join(" · ");
  // 主按钮可达名：标题 + 状态（紧凑行不显示完整状态文字，靠这里与 title 提供）
  const openSessionLabel = (s: Session) =>
    i18n.t("mobile.board.openSessionAria", { title: accessibleTitle(s), status: statusText(s) });

  // 完整卡片的状态行：文字徽标 + 未读后缀（等待与未读可同时出现）
  const renderStatusBadge = (s: Session) => (
    <span
      className={`mt-2 inline-flex items-center gap-1.5 rounded-full px-2.5 py-0.5 text-[11px] font-medium ${
        unknownWindow(s)
          ? "bg-[var(--cb)] text-[var(--mut)]"
          : BADGE_CLASS[STATUS_COLOR_KIND[s.status]]
      }`}
    >
      <span
        className={`h-1.5 w-1.5 rounded-full bg-current ${
          !unknownWindow(s) && s.status === "waiting" ? "animate-pulse" : ""
        }`}
      />
      {windowStatusLabel(s)}
      {s.unread ? i18n.t("mobile.board.unreadSuffix") : ""}
    </span>
  );

  // 置顶开关（T04）：与主按钮是兄弟节点（不嵌套 button），可达名带会话标题；
  // aria-pressed 表达置顶态。命中区与关闭按钮同规格（32px / 触屏 44px）。
  const renderPinAction = (s: Session) => {
    const pinned = isSessionPinned(preferences.pinned, s);
    const label = i18n.t(pinned ? "mobile.board.unpinAria" : "mobile.board.pinAria", {
      title: accessibleTitle(s),
    });
    return (
      <button
        type="button"
        data-testid={`pin-${s.agentType}-${s.id}`}
        aria-label={label}
        aria-pressed={pinned}
        title={label}
        onClick={(e) => {
          e.stopPropagation();
          togglePin(s);
        }}
        className={`flex h-8 w-8 shrink-0 items-center justify-center rounded-full transition-colors [@media(pointer:coarse)]:h-11 [@media(pointer:coarse)]:w-11 ${
          pinned
            ? "bg-[var(--selected)] text-[var(--accent-label)]"
            : "text-[var(--mut)] hover:opacity-70"
        }`}
      >
        <Pin size={14} aria-hidden="true" className={pinned ? "fill-current" : ""} />
      </button>
    );
  };

  // 关闭/归档开关（体验批二）：CLI=关闭终端（硬杀进历史）；APP=软归档
  // （任意状态可归档、不自动回归，可从历史页移回）。
  // 与主按钮是兄弟节点（不嵌套 button）；命中区 32px 起，触屏指针 44px。
  const renderCloseAction = (s: Session) => {
    const label = i18n.t(
      s.form === "cli" ? "mobile.board.closeTerminalAria" : "mobile.board.archiveAria"
    );
    return (
      <button
        type="button"
        hidden={s.windowIdentity !== undefined}
        data-window-identity={s.windowIdentity}
        data-testid={`card-close-${s.id}`}
        aria-label={label}
        title={label}
        onClick={(e) => {
          e.stopPropagation();
          handleCardClose(s);
        }}
        className="flex h-8 w-8 shrink-0 items-center justify-center rounded-full text-[var(--mut)] transition-opacity hover:opacity-70 [@media(pointer:coarse)]:h-11 [@media(pointer:coarse)]:w-11"
      >
        {s.form === "cli" ? <Power size={14} /> : <Archive size={14} />}
      </button>
    );
  };

  // 完整卡片 = 原四行结构（工具行 / 会话名 / 最新消息 / 状态）。
  // 主内容是真 button（键盘可打开），关闭/归档是绝对定位的兄弟 button。
  const renderSessionCard = (s: Session) => {
    const edge =
      theme === "dark" ? TOOL_BRAND_COLORS_DARK[s.agentType] : TOOL_BRAND_COLORS[s.agentType];
    const title = sessionTitle(s);
    const summary = displaySessionSummary(s, i18n.t);
    const label = windowLabel(s);
    const selected = selectedSessionKey === boardSessionKey(s);
    return (
      <li
        key={boardSessionKey(s)}
        data-testid={`session-${s.agentType}-${s.id}`}
        data-session-key={boardSessionKey(s)}
        data-window-identity={s.windowIdentity}
        data-selected={selected ? "true" : "false"}
        onClick={onOpenSession ? () => onOpenSession(s) : undefined}
        className={`board-full-card relative overflow-hidden rounded-[var(--rr)] border bg-[var(--cbg)] p-3 ${
          accent === "edge" ? "pl-4" : ""
        } ${onOpenSession ? "cursor-pointer" : ""}`}
        style={{
          borderColor: selected
            ? "var(--accent-edge)"
            : accent === "tint"
              ? `color-mix(in srgb, ${edge} 28%, var(--cb))`
              : "var(--cb)",
          background: selected
            ? "var(--selected)"
            : accent === "tint"
              ? `color-mix(in srgb, ${edge} 7%, var(--cbg))`
              : "var(--cbg)",
          boxShadow: "var(--sh)",
        }}
      >
        {/* 品牌点缀（外观配置器四式）：左彩檐（默认）/ 顶部细线 / 淡底渲染（上两行 style）/ 无檐 */}
        {accent === "edge" && (
          <span
            aria-hidden
            className="absolute inset-y-0 left-0 w-1"
            style={{ background: edge }}
          />
        )}
        {accent === "top" && (
          <span
            aria-hidden
            className="absolute inset-x-0 top-0 h-[2.5px]"
            style={{ background: edge }}
          />
        )}
        <button
          type="button"
          data-testid={`session-open-${s.agentType}-${s.id}`}
          onClick={
            onOpenSession
              ? (e) => {
                  e.stopPropagation();
                  onOpenSession(s);
                }
              : undefined
          }
          disabled={!onOpenSession}
          aria-current={selected ? "page" : undefined}
          className={`block w-full text-left ${onOpenSession ? "cursor-pointer" : ""}`}
        >
          {/* 首行给右上角置顶/关闭按钮留位，触屏保留 44px 命中区。 */}
          <span className="board-full-card-meta flex items-center gap-2 pr-[4.5rem] [@media(pointer:coarse)]:pr-[5.75rem]">
            {/* 桌面组件但零 Tauri 依赖，移动 bundle 可直接 import（控制者裁决） */}
            <ToolIcon
              toolId={s.agentType}
              size={18}
              className="board-full-card-tool-icon shrink-0"
            />
            <span className="shrink-0 text-sm font-semibold">
              {i18n.t(TOOL_LABEL_KEYS[s.agentType])}
            </span>
            <span className="truncate text-xs text-[var(--mut)]">{s.projectName}</span>
            <span className="ml-auto shrink-0 font-mono text-[11px] text-[var(--mut)]">
              {label && !s.lastActivityAt ? label : formatRelativeTime(s.lastActivityAt, now)}
            </span>
          </span>
          {/* 副行（P8c 定稿）：标题+最新消息预览（现有数据重新排布，无新 API） */}
          <span
            className="board-full-card-detail mt-1 block truncate text-sm font-semibold [@media(pointer:coarse)]:pr-[5.75rem]"
            title={title}
          >
            {title}
          </span>
          {summary && (
            <span className="board-full-card-detail mt-0.5 block truncate text-xs text-[var(--mut)] [@media(pointer:coarse)]:pr-[5.75rem]">
              {summary}
            </span>
          )}
          {renderStatusBadge(s)}
          {label && s.lastActivityAt && (
            <span className="ml-2 text-xs whitespace-nowrap text-[var(--mut)] tabular-nums">
              {label}
            </span>
          )}
        </button>
        <span className="board-full-card-actions absolute top-2 right-2 flex items-center gap-0.5">
          {renderPinAction(s)}
          {renderCloseAction(s)}
        </span>
      </li>
    );
  };

  // 紧凑一行：主按钮承载工具/会话名/行内状态/时间；关闭/归档是兄弟按钮。
  // 项目排序时项目名在组标题（showProject=false），其余排序在副行显示项目。
  // 行内状态只用彩点 + 未读小标（完整状态文字放进主按钮可达名与 title），
  // 避免 320px 下状态徽标吃掉会话标题宽度。
  const renderCompactRow = (s: Session, showProject: boolean) => {
    const tool = i18n.t(TOOL_LABEL_KEYS[s.agentType]);
    const meta = showProject && s.projectName ? `${tool} · ${s.projectName}` : tool;
    const title = sessionTitle(s);
    const label = windowLabel(s);
    const openLabel = openSessionLabel(s);
    const selected = selectedSessionKey === boardSessionKey(s);
    return (
      <li
        key={boardSessionKey(s)}
        data-testid={`session-${s.agentType}-${s.id}`}
        data-session-key={boardSessionKey(s)}
        data-window-identity={s.windowIdentity}
        data-selected={selected ? "true" : "false"}
        onClick={onOpenSession ? () => onOpenSession(s) : undefined}
        className={`flex items-center gap-0.5 border-b border-[var(--stroke-subtle)] px-0.5 py-0.5 last:border-b-0 ${
          onOpenSession ? "cursor-pointer" : ""
        }`}
        style={
          selected
            ? { background: "var(--selected)", boxShadow: "inset 2px 0 0 var(--accent-edge)" }
            : undefined
        }
      >
        <button
          type="button"
          data-testid={`session-open-${s.agentType}-${s.id}`}
          onClick={
            onOpenSession
              ? (e) => {
                  e.stopPropagation();
                  onOpenSession(s);
                }
              : undefined
          }
          disabled={!onOpenSession}
          aria-label={openLabel}
          aria-current={selected ? "page" : undefined}
          title={openLabel}
          className={`flex min-w-0 flex-1 items-center gap-2 rounded-lg px-2 py-2 text-left ${
            onOpenSession ? "cursor-pointer" : ""
          }`}
        >
          <ToolIcon toolId={s.agentType} size={16} className="shrink-0" />
          <span className="min-w-0 flex-1">
            <span className="block truncate text-sm font-medium" title={title}>
              {title}
            </span>
            <span className="block truncate text-[11px] text-[var(--mut)]">{meta}</span>
          </span>
          <span className="inline-flex shrink-0 items-center gap-1" title={statusText(s)}>
            <span
              className={`h-2 w-2 rounded-full ${unknownWindow(s) ? "bg-[var(--mut)]" : STATUS_DOT_COLOR[s.status]} ${
                !unknownWindow(s) && s.status === "waiting" ? "animate-pulse" : ""
              }`}
            />
            {s.unread && (
              <span className="rounded-full border border-[var(--stroke-subtle)] px-1 text-[10px] font-medium text-[var(--mut)]">
                {i18n.t("mobile.board.unreadBadge")}
              </span>
            )}
          </span>
          <span className="shrink-0 text-right font-mono text-[11px] text-[var(--mut)]">
            {(!label || s.lastActivityAt) && (
              <span className="block">{formatRelativeTime(s.lastActivityAt, now)}</span>
            )}
            {label && <span className="block">{label}</span>}
          </span>
        </button>
        {renderPinAction(s)}
        {renderCloseAction(s)}
      </li>
    );
  };

  // 项目组：标题可折叠（aria-expanded + 明确的收起/展开可达名），折叠只影响本地渲染。
  // 组标题重名时（同名不同目录）补完整路径：视觉截断、title 暴露全路径，
  // 收起/展开可达名也带路径，读屏器与悬停都能区分两组。
  // T04 组级操作：拖拽把手（整组移动）+ 键盘上移/下移按钮；长项目名在 toggle 内
  // truncate，把手与移动按钮 shrink-0，320px 下不会被挤出屏。未归类组恒最后，不给移序。
  const renderProjectGroup = (section: (typeof boardView.sections)[number]) => {
    const collapsed = collapsedProjects.has(section.key);
    const label = section.label ?? i18n.t("mobile.board.ungrouped");
    const pathSuffix = section.labelCollision && section.projectPath ? section.projectPath : null;
    const displayLabel = pathSuffix
      ? i18n.t("mobile.board.projectWithPath", { project: label, path: pathSuffix })
      : label;
    const testKey = section.projectPath ?? "ungrouped";
    const projectSections = boardView.sections.filter((item) => item.projectPath !== null);
    const sectionIndex =
      section.projectPath === null
        ? -1
        : projectSections.findIndex((item) => item.key === section.key);
    const previousPath = sectionIndex > 0 ? projectSections[sectionIndex - 1].projectPath : null;
    const nextPath =
      sectionIndex >= 0 && sectionIndex < projectSections.length - 1
        ? projectSections[sectionIndex + 1].projectPath
        : null;
    const isDragging = projectDrag?.path === section.projectPath;
    const isDropTarget = projectDrag?.targetPath === section.projectPath && !isDragging;
    const dragLabel = i18n.t("mobile.board.dragProjectAria", { project: displayLabel });
    const moveUpLabel = i18n.t("mobile.board.moveProjectUpAria", { project: displayLabel });
    const moveDownLabel = i18n.t("mobile.board.moveProjectDownAria", { project: displayLabel });
    return (
      <section
        key={section.key}
        data-testid={`project-group-${testKey}`}
        data-project-path={section.projectPath ?? undefined}
        data-dragging={isDragging ? "true" : undefined}
        data-drop-target={isDropTarget ? "true" : undefined}
        className={`rounded-lg ${
          isDropTarget ? "bg-[var(--selected)] ring-1 ring-[var(--accent-edge)]" : ""
        } ${isDragging ? "opacity-60" : ""}`}
      >
        <div className="flex items-center gap-0.5">
          {section.projectPath !== null && (
            <button
              type="button"
              data-testid={`project-drag-${testKey}`}
              // 指针专用把手：不进键盘 Tab 序、不对读屏器暴露（键盘用户用右侧上移/下移按钮；
              // 纯图标按钮无独立键盘语义，避免读屏器出现一个「点了没反应」的控件）。
              tabIndex={-1}
              aria-hidden="true"
              title={dragLabel}
              onPointerDown={(e) => {
                if (e.pointerType === "mouse" && e.button !== 0) return;
                const handle = e.currentTarget;
                const path = section.projectPath as string;
                try {
                  handle.setPointerCapture?.(e.pointerId);
                } catch {
                  /* 不支持指针捕获的环境：window 监听 + blur 取消兜底 */
                }
                projectDragRef.current = {
                  path,
                  targetPath: null,
                  pointerId: typeof e.pointerId === "number" ? e.pointerId : null,
                  handle,
                };
                setProjectDrag({ path, targetPath: null });
                e.preventDefault();
              }}
              onPointerCancel={() => endProjectDrag(false)}
              onLostPointerCapture={() => endProjectDrag(false)}
              className="flex h-7 w-7 shrink-0 cursor-grab touch-none items-center justify-center rounded-lg text-[var(--mut)] hover:bg-[var(--selected)] [@media(pointer:coarse)]:h-11 [@media(pointer:coarse)]:w-11"
            >
              <GripVertical size={13} aria-hidden="true" />
            </button>
          )}
          <button
            type="button"
            data-testid={`project-group-toggle-${testKey}`}
            aria-expanded={!collapsed}
            aria-label={i18n.t(
              collapsed ? "mobile.board.expandProjectAria" : "mobile.board.collapseProjectAria",
              { project: displayLabel }
            )}
            onClick={() => toggleProjectCollapsed(section.key)}
            className="flex min-w-0 flex-1 items-center gap-1.5 rounded-lg px-1.5 py-1 text-left"
          >
            <ChevronRight
              size={13}
              aria-hidden="true"
              className={`shrink-0 text-[var(--mut)] transition-transform ${
                collapsed ? "" : "rotate-90"
              }`}
            />
            <Folder size={13} aria-hidden="true" className="shrink-0 text-[var(--mut)]" />
            <span className="min-w-0 flex-1">
              <span className="block truncate text-xs font-semibold text-[var(--tx)]">{label}</span>
              {pathSuffix && (
                <span
                  data-testid="project-group-path"
                  className="block truncate text-[10px] text-[var(--mut)]"
                  title={pathSuffix}
                >
                  {pathSuffix}
                </span>
              )}
            </span>
            <span className="shrink-0 font-mono text-[11px] text-[var(--mut)]">
              {section.sessions.length}
            </span>
          </button>
          {section.projectPath !== null && (
            <span className="flex shrink-0 items-center">
              <button
                type="button"
                data-testid={`project-move-up-${testKey}`}
                aria-label={moveUpLabel}
                title={moveUpLabel}
                disabled={previousPath === null}
                onClick={() => {
                  if (previousPath !== null)
                    moveProjectGroup(section.projectPath as string, previousPath);
                }}
                className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--mut)] hover:bg-[var(--selected)] disabled:opacity-30 disabled:hover:bg-transparent [@media(pointer:coarse)]:h-11 [@media(pointer:coarse)]:w-11"
              >
                <ChevronUp size={13} aria-hidden="true" />
              </button>
              <button
                type="button"
                data-testid={`project-move-down-${testKey}`}
                aria-label={moveDownLabel}
                title={moveDownLabel}
                disabled={nextPath === null}
                onClick={() => {
                  if (nextPath !== null) moveProjectGroup(section.projectPath as string, nextPath);
                }}
                className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--mut)] hover:bg-[var(--selected)] disabled:opacity-30 disabled:hover:bg-transparent [@media(pointer:coarse)]:h-11 [@media(pointer:coarse)]:w-11"
              >
                <ChevronDown size={13} aria-hidden="true" />
              </button>
            </span>
          )}
        </div>
        {!collapsed &&
          (preferences.view.density === "full" ? (
            <ul className="mt-1.5 space-y-2.5" data-density="full">
              {section.sessions.map(renderSessionCard)}
            </ul>
          ) : (
            <ul
              className="mt-1 overflow-hidden rounded-[var(--rr)] border border-[var(--stroke)] bg-[var(--cbg)]"
              data-density="compact"
            >
              {section.sessions.map((s) => renderCompactRow(s, false))}
            </ul>
          ))}
      </section>
    );
  };

  // 置顶区（规范 §2.2）：三种排序 / 两种密度共享，位于主体之前；无匹配不渲染。
  // 项目排序时位于项目组之外，紧凑行仍显示项目来源（showProject=true）。
  const renderPinnedSection = () => {
    const pinned = boardView.pinned;
    if (!pinned) return null;
    return (
      <section
        data-testid="pinned-section"
        aria-label={i18n.t("mobile.board.pinnedSection")}
        className="mb-2"
      >
        <div className="flex items-center gap-1.5 px-1.5 py-1">
          <Pin size={13} aria-hidden="true" className="shrink-0 text-[var(--accent-label)]" />
          <span className="text-xs font-semibold text-[var(--mut)]">
            {i18n.t("mobile.board.pinnedSection")}
          </span>
        </div>
        {preferences.view.density === "full" ? (
          <ul className="space-y-2.5" data-density="full">
            {pinned.sessions.map(renderSessionCard)}
          </ul>
        ) : (
          <ul
            className="overflow-hidden rounded-[var(--rr)] border border-[var(--stroke)] bg-[var(--cbg)]"
            data-density="compact"
          >
            {pinned.sessions.map((s) => renderCompactRow(s, true))}
          </ul>
        )}
      </section>
    );
  };

  const renderBoardSections = () => {
    const pinnedSection = renderPinnedSection();
    if (preferences.view.sort === "project") {
      return (
        <>
          {pinnedSection}
          {boardView.sections.length > 0 && (
            <div className="space-y-2" data-testid="project-groups">
              {boardView.sections.map(renderProjectGroup)}
            </div>
          )}
        </>
      );
    }
    const visible = boardView.sections[0]?.sessions ?? [];
    return (
      <>
        {pinnedSection}
        {visible.length > 0 &&
          (preferences.view.density === "full" ? (
            <ul className="space-y-2.5" data-testid="board-list" data-density="full">
              {visible.map(renderSessionCard)}
            </ul>
          ) : (
            <ul
              className="overflow-hidden rounded-[var(--rr)] border border-[var(--stroke)] bg-[var(--cbg)]"
              data-testid="board-list"
              data-density="compact"
            >
              {visible.map((s) => renderCompactRow(s, true))}
            </ul>
          ))}
      </>
    );
  };

  return (
    <div
      ref={boardRootRef}
      data-testid="board-root"
      data-compact-header={compactHeader ? "true" : "false"}
      className="surface-board min-h-screen px-4 py-4 [font-family:var(--font-ui)] text-[var(--tx)]"
    >
      {/* C11：手机首页唯一一排顶栏——兔维斯标识 + Tuvis + 新建/历史/音量/皮肤/
          文字大小 + 齿轮。不再有独立品牌区或「会话看板」标题；音量/皮肤/文字在
          容器过窄（compactHeader）时收进齿轮（远程设置页）。 */}
      <header className="flex items-center gap-1.5 pt-3 pb-2">
        <img src={logoLight} alt="" className="h-7 w-7 shrink-0 rounded-lg dark:hidden" />
        <img src={logoDark} alt="" className="hidden h-7 w-7 shrink-0 rounded-lg dark:block" />
        {/* A2 复审：极端窄宽 + 粗指针下按钮组占 5×44px；品牌标题可收缩截断，
            确保先截标题、绝不裁按钮。文字保留（仅在空间不足时省略号）。 */}
        <span className="min-w-0 truncate text-lg font-bold">Tuvis</span>
        {!compactHeader && host && (
          <>
            <span className="hidden shrink-0 font-mono text-xs text-[var(--mut)] min-[560px]:inline">
              v{host.version}
            </span>
            <span className="hidden min-w-0 truncate text-sm text-[var(--mut)] min-[560px]:inline">
              {host.name}
            </span>
          </>
        )}
        {!compactHeader && (
          <span className="hidden shrink-0 text-xs text-[var(--mut)] sm:inline">
            {data
              ? i18n.t("mobile.board.sessionCount", { count: data.totalCount })
              : i18n.t("mobile.board.loading")}
          </span>
        )}
        <span
          className={`ml-auto flex shrink-0 items-center ${compactHeader ? "gap-1" : "gap-1.5"}`}
        >
          <button
            type="button"
            data-testid="create-open"
            onClick={() => setCreateOpen(true)}
            className="board-header-btn"
            aria-label={i18n.t("mobile.board.createAria")}
            title={i18n.t("mobile.board.createAria")}
          >
            <Plus size={15} aria-hidden="true" />
          </button>
          <button
            type="button"
            data-testid="history-open"
            onClick={onOpenHistory}
            className="board-header-btn"
            aria-label={i18n.t("mobile.board.historyAria")}
            title={i18n.t("mobile.board.historyAria")}
          >
            <Archive size={15} aria-hidden="true" />
          </button>
          {/* UI-3：分栏是独立入口（不塞进齿轮菜单）；按甲栏**实际宽度**决定是否
              显示文字，窄栏保留图标 + 可访问名称。 */}
          {onOpenLayout && (
            <button
              type="button"
              data-testid="board-layout-open"
              onClick={onOpenLayout}
              aria-label={i18n.t("mobile.workspace.layoutAria")}
              title={i18n.t("mobile.workspace.layoutAria")}
              className="board-header-btn"
            >
              <PanelLeft size={15} aria-hidden="true" />
            </button>
          )}
          {!compactHeader && (
            <>
              <button
                type="button"
                data-testid="sound-toggle"
                onClick={() => {
                  toggleSoundEnabled();
                }}
                aria-label={i18n.t(
                  soundOn ? "mobile.board.soundOnAria" : "mobile.board.soundOffAria"
                )}
                aria-pressed={soundOn}
                title={i18n.t(soundOn ? "mobile.board.soundOnTitle" : "mobile.board.soundOffTitle")}
                className="board-header-btn"
              >
                {soundOn ? <Volume2 size={14} /> : <VolumeX size={14} />}
              </button>
              <button
                type="button"
                data-testid="theme-toggle"
                onClick={() => {
                  toggleTheme();
                }}
                aria-label={i18n.t(
                  theme === "dark" ? "mobile.board.themeToLight" : "mobile.board.themeToDark"
                )}
                className="board-header-btn"
              >
                {theme === "dark" ? <Sun size={14} /> : <Moon size={14} />}
              </button>
            </>
          )}
          {/* 语言沿用现有入口（低频项不并入齿轮——远程设置页没有语言控件）。 */}
          <button
            type="button"
            data-testid="language-toggle"
            onClick={toggleLanguage}
            aria-label={langToggleLabel}
            title={langToggleLabel}
            className="board-header-btn board-header-btn--wide gap-1"
          >
            <Languages size={14} />
            <span
              aria-hidden="true"
              className={`text-[10px] leading-none font-medium ${compactHeader ? "hidden" : ""}`}
            >
              {lang === "zh" ? "ZH" : "EN"}
            </span>
          </button>
          {/* UI-3：齿轮是**一击直达**远程设置的独立入口（不再先开二级菜单）；
              分栏由同排的 board-layout-open 独立承担。 */}
          <button
            type="button"
            ref={(element) => {
              settingsMenuTriggerRef.current = element;
              if (settingsTriggerRef) settingsTriggerRef.current = element;
            }}
            data-testid="board-settings-menu"
            aria-label={i18n.t("mobile.remoteSettings.open")}
            title={i18n.t("mobile.remoteSettings.open")}
            onClick={(event) => onOpenSettings?.(event.currentTarget)}
            className="board-header-btn"
          >
            <Settings size={15} aria-hidden="true" />
          </button>
        </span>
      </header>

      {hostFailed && (
        <div
          data-testid="host-identity-failed"
          role="status"
          className="mb-3 flex items-center gap-2 rounded-lg bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-400"
        >
          <span className="min-w-0 flex-1">
            {i18n.t("mobile.workspace.hostIdentityUnavailable")}
          </span>
          <button
            type="button"
            data-testid="host-identity-retry"
            onClick={() => setHostRetryNonce((n) => n + 1)}
            className="shrink-0 rounded-full border border-amber-500/40 bg-[var(--cbg)] px-2.5 py-1 text-[var(--tx)]"
          >
            {i18n.t("mobile.workspace.hostIdentityRetry")}
          </button>
        </div>
      )}

      {loadError && (
        <p className="mb-3 rounded-lg bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-400">
          {i18n.t("mobile.board.loadError")}
        </p>
      )}
      {/* C06：偏好未保存的内联常驻提示（不用 toast——自动消失后用户会以为已保存） */}
      {prefsSaveError && (
        <p
          role="status"
          data-testid="board-prefs-save-failed"
          className="mb-3 rounded-lg bg-amber-500/10 px-3 py-2 text-xs text-amber-700 dark:text-amber-400"
        >
          {i18n.t("mobile.board.prefsSaveError")}
        </p>
      )}

      {/* 跃迁横幅（M3 Task 6 提醒三件套之一）：SSE transition 边沿驱动，展示
          「工具 · 项目 · 前态 → 后态 · 消息预览」，BANNER_TTL_MS 后自动消失。
          与 loadError 横幅并列而非互斥——断流恢复期的跃迁提醒仍有意义；
          aria-live=polite 供读屏器播报（看板是信息类界面，不用 assertive 打断）*/}
      {banners.length > 0 && (
        <ul aria-live="polite" data-testid="transition-banners" className="mb-3 space-y-1">
          {banners.map((b) => (
            <li
              key={b.key}
              className="truncate rounded-lg border border-[var(--cb)] bg-[var(--cbg)] px-3 py-2 text-xs text-[var(--mut)]"
            >
              {b.text}
            </li>
          ))}
        </ul>
      )}

      {/* 工具过滤 chips（P8d/P8e）：受管∩有卡 + 全部，按活跃排序；溢出时折叠为一行。
          结构（fix round 1，Important）：展开/收起按钮是裁剪行的**兄弟节点**——
          旧实现把按钮放在裁剪行内，折叠态横向溢出时按钮整体被裁到屏外不可达。
          折叠只作用于 chips 行自身（max-height 纵向裁「第二行起」，保留 flex-wrap，
          不再用 nowrap 横向裁行尾）。data-testid 供测试精确定位 */}
      <div className="mb-3 flex items-start gap-2">
        <div
          ref={chipsRowRef}
          data-testid="tool-chips"
          className="flex min-w-0 flex-1 flex-wrap content-start items-center gap-x-2 gap-y-3"
          style={
            chipsOverflow && !chipsExpanded
              ? { maxHeight: CHIPS_COLLAPSED_HEIGHT, overflow: "hidden" }
              : undefined
          }
        >
          <button
            type="button"
            aria-pressed={filter === "all"}
            onClick={() => setFilter("all")}
            className={chipCls(filter === "all")}
          >
            {i18n.t("mobile.board.filterAll")}
          </button>
          {sortedCardTools.map((tool) => (
            <button
              key={tool}
              type="button"
              aria-pressed={filter === tool}
              onClick={() => setFilter(tool)}
              className={chipCls(filter === tool)}
            >
              {i18n.t(TOOL_LABEL_KEYS[tool])}
            </button>
          ))}
        </div>
        {chipsOverflow && (
          <button
            type="button"
            onClick={() => setChipsExpanded((v) => !v)}
            className="inline-flex min-h-8 shrink-0 items-center rounded-full border border-[var(--cb)] bg-[var(--cbg)] px-3 text-xs text-[var(--mut)]"
          >
            {chipsExpanded ? i18n.t("mobile.board.collapse") : i18n.t("mobile.board.expand")}
          </button>
        )}
      </div>

      {/* T03 两个独立分段控件（工具 chips 行之下、列表之上）：排序与密度互不影响，
          切换只改本地视图状态（T04：同时写入浏览器偏好）；当前工具过滤、会话选中与
          滚动容器均保留。role=group + aria-label 给读屏器提供「这一组按钮在控制什么」，
          aria-pressed 表达当前选中（T01 .ui-tab 提供选中底/边/字重与键盘焦点）。 */}
      <div className="mb-3 flex flex-wrap items-center gap-2" data-testid="board-view-controls">
        <div
          role="group"
          aria-label={i18n.t("mobile.board.sortGroupAria")}
          className="inline-flex items-center gap-0.5 rounded-lg border border-[var(--stroke)] bg-[var(--control-fill)] p-[3px]"
        >
          {BOARD_SORTS.map((sort) => (
            <button
              key={sort}
              type="button"
              data-testid={`board-sort-${sort}`}
              aria-pressed={preferences.view.sort === sort}
              onClick={() => updateView({ sort })}
              className="ui-tab"
            >
              {i18n.t(SORT_LABEL_KEYS[sort])}
            </button>
          ))}
        </div>
        <div
          role="group"
          aria-label={i18n.t("mobile.board.densityGroupAria")}
          className="inline-flex items-center gap-0.5 rounded-lg border border-[var(--stroke)] bg-[var(--control-fill)] p-[3px]"
        >
          {BOARD_DENSITIES.map((density) => (
            <button
              key={density}
              type="button"
              data-testid={`board-density-${density}`}
              aria-pressed={preferences.view.density === density}
              onClick={() => updateView({ density })}
              className="ui-tab"
            >
              {i18n.t(DENSITY_LABEL_KEYS[density])}
            </button>
          ))}
        </div>
      </div>

      {filteredSessions.length === 0 ? (
        <p className="py-16 text-center text-sm text-[var(--mut)]">
          {filteredOut ? i18n.t("mobile.board.filteredEmpty") : i18n.t("mobile.board.empty")}
        </p>
      ) : (
        renderBoardSections()
      )}

      {/* 新建会话面板（Phase C C11）：全屏浮层。受管名单（P8d host 载荷）+ 安装探测
          名单（P1-9）与看板快照透传——done 后等新卡上板即以真实 Session 复用
          onOpenSession（App.setSelected）跳详情，不新造路由 */}
      {(createOpen || createActive) && (
        <div hidden={!createOpen}>
          <CreateSessionSheet
            visible={createOpen}
            enabledTools={enabledTools}
            installedTools={installedTools}
            boardSessions={data?.sessions ?? []}
            hostName={host?.name ?? null}
            hostId={host?.hostId ?? null}
            onOpenSession={onOpenSession}
            onActivityChange={setCreateActive}
            onClose={() => setCreateOpen(false)}
          />
        </div>
      )}
    </div>
  );
}
