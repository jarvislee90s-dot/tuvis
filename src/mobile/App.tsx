import {
  memo,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { Toaster, toast } from "sonner";
import {
  ArrowLeft,
  Check,
  FoldVertical,
  MessageSquare,
  PanelLeft,
  RotateCw,
  Settings,
  UnfoldVertical,
} from "lucide-react";
import { ArchiveWorkspace } from "./ArchiveBoard";
import Board from "./Board";
import { sessionIdentityKey, unknownWindow, windowGeneration } from "./board-logic";
import PairPage from "./PairPage";
import RemoteSettings from "./RemoteSettings";
import SessionDetail, { type SessionDetailPresentation, type WindowHeader } from "./SessionDetail";
import {
  EMPTY_WORKSPACE_STATE,
  bindWorkspaceSend,
  createWorkspaceStore,
  workspaceKey,
  type WorkspacePatch,
  type WorkspacePendingSend,
} from "./workspace-state";
import type { PendingAttachment } from "./attachments";
import {
  REMOTE_PREFERENCES_PENDING_SCOPE,
  applyRemoteUiScale,
  currentRemotePreferences,
  remotePreferencesHostScope,
  setRemotePreferencesScope,
  subscribeRemotePreferences,
} from "./remote-preferences";
import { applyRemoteTheme } from "./theme";
import { advancePairingEpoch, isPairingEpochCurrent } from "./pairing-epoch";
import { fetchPairStatus, rememberConfirmedHostId } from "./api";
import {
  DEFAULT_LAYOUT_THRESHOLDS,
  boardPaneWidthRange,
  clampBoardPaneWidth,
  defaultBoardPaneWidth,
  downgradeLayoutForSpace,
  layoutFits,
  layoutIncludes,
  layoutOptions,
  layoutWithConversation,
  layoutWithDetail,
  layoutWithoutDetail,
  resolveEntryLayout,
  resolveResizeLayout,
  resolveWidthTier,
  workspacePaneMetrics,
  type LayoutUnavailableReason,
  type ResizeLayoutState,
  type WidthTier,
  type WorkspaceLayout,
} from "./workspace-layout";
import BoardSplitHandle from "./BoardSplitHandle";
import i18n from "@/i18n";
import { displaySessionTitle } from "@/lib/sessionWindow";
import type { Session } from "@/types/session";

/** Session 字段全为原始值（string|number|boolean|null）→ 逐字段浅比较即全等。
 *  T1 活状态流：用于「活会话与本轮数据无变化时复用旧引用」，避免每拍数据都换
 *  selected 对象身份引起详情页无谓重渲染 */
function shallowEqualSession(a: Session, b: Session): boolean {
  const keys = Object.keys(a) as (keyof Session)[];
  if (keys.length !== Object.keys(b).length) return false;
  return keys.every((k) => a[k] === b[k]);
}

/** UI-2：读取页面实际根字号（CSS px）。界面大小（data-ui-scale）与系统大字都会
 *  改变它；栏位最低宽与分隔条都按该实际值换算（rem → px），不用 DPR 推算倍率。
 *  jsdom/旧内核拿不到有效值按标准 16px 兜底。 */
function readRootFontSizePx(): number {
  if (typeof window === "undefined" || typeof document === "undefined") return 16;
  try {
    const size = Number.parseFloat(window.getComputedStyle(document.documentElement).fontSize);
    return Number.isFinite(size) && size > 0 ? size : 16;
  } catch {
    return 16;
  }
}

/** T05：工作区快照每次草稿/滚动写回都会让 App 重渲染；Board 常驻挂载，
 *  但不应跟着详情页的输入逐键重渲染。Board 的入参全部由 App 稳定持有，memo 后
 *  父层状态变化不会触碰它（Board 自身 SSE/轮询仍照常更新自己）。 */
const BoardView = memo(Board);

// ===== T06：六种工作区组合的显示文案与不可用原因 =====
const LAYOUT_LABEL_KEYS: Record<WorkspaceLayout, string> = {
  a: "mobile.workspace.layoutA",
  b: "mobile.workspace.layoutB",
  c: "mobile.workspace.layoutC",
  ab: "mobile.workspace.layoutAB",
  bc: "mobile.workspace.layoutBC",
  abc: "mobile.workspace.layoutABC",
};

const LAYOUT_REASON_KEYS: Record<LayoutUnavailableReason, string> = {
  "needs-session": "mobile.workspace.reasonNeedsSession",
  "needs-two-pane": "mobile.workspace.reasonNeedsTwoPane",
  "needs-three-pane": "mobile.workspace.reasonNeedsThreePane",
};

function layoutLabel(layout: WorkspaceLayout): string {
  return i18n.t(LAYOUT_LABEL_KEYS[layout]);
}

/** 布局菜单右侧缩略图（A1 方案 B，2026-12-06）：严格按生产页的甲（左）→乙→丙（右）
 *  顺序绘制。甲 = 靛蓝轻色相 + 3 条卡片横条；乙 = 青绿轻色相 + 2 条左右错开气泡；
 *  丙 = 琥珀轻色相 + 1 条标题横杠 + 2 条正文行。轻色相与微结构见 mobile.css 的
 *  `.layout-thumb*`（昼夜双态）；`aria-hidden` 与 data-testid / data-panes /
 *  data-pane 是既有测试钩子，不得改动。 */
function LayoutThumbnail({ layout, board = false }: { layout: WorkspaceLayout; board?: boolean }) {
  return (
    <span
      aria-hidden="true"
      data-testid={`${board ? "board-" : ""}layout-thumbnail-${layout}`}
      data-panes={[...layout].join(",")}
      className="flex h-6 w-11 shrink-0 gap-0.5 rounded border border-[var(--control-edge)] bg-[var(--pg)] p-0.5"
    >
      {[...layout].map((pane) => (
        <span
          key={pane}
          data-pane={pane}
          className={`layout-thumb-pane layout-thumb-pane--${pane}`}
        >
          {pane === "a" ? (
            <>
              <span className="layout-thumb-card" />
              <span className="layout-thumb-card" />
              <span className="layout-thumb-card" />
            </>
          ) : pane === "b" ? (
            <>
              <span className="layout-thumb-bubble" />
              <span className="layout-thumb-bubble layout-thumb-bubble--right" />
            </>
          ) : (
            <>
              <span className="layout-thumb-heading" />
              <span className="layout-thumb-line" />
              <span className="layout-thumb-line" />
            </>
          )}
        </span>
      ))}
    </span>
  );
}

/** 工作区布局状态机（T06；UI-2 2026-12-02 修订）：档位、当前组合、手选标记、
 *  甲栏宽度。六种组合全部水平并排；「乙丙上下」与「全屏阅读」已删除，
 *  独立阅读由「仅详情」（丙）承接。 */
interface WorkspaceLayoutState {
  tier: WidthTier;
  layout: WorkspaceLayout;
  manual: boolean;
  /** 甲栏用户拖动宽度（CSS px）；null = 尚未拖动，按 CSS 默认比例 */
  boardWidth: number | null;
  /** 「仅详情」（丙）进入前的组合：跨档保持丙，返回时按「同档恢复进入前 /
   *  跨档取当前默认」还原（spec §1.2；原全屏阅读保护的承接者）。 */
  readingReturn: ResizeLayoutState | null;
}

function initialTier(): WidthTier {
  if (typeof window === "undefined") return 1;
  return resolveWidthTier(
    window.innerWidth,
    DEFAULT_LAYOUT_THRESHOLDS,
    workspacePaneMetrics(readRootFontSizePx())
  );
}

// 配对状态机（轮询全部由 Board 自持，App 只持状态标记）：
// - null  探测中：首帧即出配对页（沿用 Task 5 不闪白口径），Board 在底下挂载完成首次探测；
//         Board 首拍拉到数据后回调 onPaired（Board 内 ref 保证只发一次）翻转为 true，配对页随即卸载
//         —— 已配对设备（cookie 有效）刷新页面 / 重开 PWA 即由此免重配
// - true  已配对：工作区外壳可见（T06 六种栏位由顶层布局控件决定）
// - false 设备失效：Board 收 403 回调后置 false 并卸载（停轮询），回配对页；
//         重新配对成功 → true → Board 重新挂载恢复轮询
export default function App() {
  const [paired, setPaired] = useState<boolean | null>(null);
  const [pendingApproval, setPendingApproval] = useState(false);
  const [boardProbeEnabled, setBoardProbeEnabled] = useState(false);
  const [probeNetworkError, setProbeNetworkError] = useState(false);
  const pairStatusSeqRef = useRef(0);
  /** F05：已核实的主机身份（Board 从 /host 载荷上报的 `name|platform`）。
   *  null = 本次配对尚未确认主机 —— 工作区/偏好只允许落在中性的 unconfirmed/pending
   *  scope，绝不恢复本 origin 下任何旧主机的状态。配对失效时清空。 */
  const [hostIdentity, setHostIdentity] = useState<string | null>(null);
  const hostIdentityRef = useRef<string | null>(null);
  /** 配对状态镜像（F05 竞态防御）：旧 Board 在设备失效后、卸载提交前仍可能收到
   *  迟到的 /host 响应；paired=false 期间的迟到身份一律忽略，避免回填旧主机。 */
  const pairedRef = useRef<boolean | null>(null);
  const workspaceOrigin = typeof window === "undefined" ? "server" : window.location.origin;
  // 当前查看的会话（工作区的唯一选中状态）：null = 看板首页（甲）。
  useEffect(() => {
    if (paired !== null) return;
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const schedule = () => {
      if (!alive) return;
      timer = setTimeout(() => void probe(), 2500);
    };
    const probe = async () => {
      timer = null;
      try {
        const status = await fetchPairStatus();
        if (!alive) return;
        setProbeNetworkError(false);
        if (status.state === "paired") {
          setPendingApproval(!status.approved);
          pairedRef.current = status.approved;
          setPaired(status.approved);
        } else if (status.state === "unpaired") {
          setPendingApproval(false);
          pairedRef.current = false;
          setPaired(false);
        } else if (status.state === "unsupported") {
          setBoardProbeEnabled(true);
        } else {
          setProbeNetworkError(true);
          schedule();
        }
      } catch {
        if (!alive) return;
        setProbeNetworkError(true);
        schedule();
      }
    };
    void probe();
    return () => {
      alive = false;
      if (timer) clearTimeout(timer);
    };
  }, [paired]);
  // T1 活状态流：进入详情时定格的快照经 handleSessionsChanged 按 (agentType,id)
  // 对齐到 Board 既有轮询数据（SSE 跃迁/快照 + 降级 3s 轮询）——停留详情期间
  // status 自动更新（红卡/总结横幅自动切换），无需重进详情
  const [selected, setSelected] = useState<Session | null>(null);
  // B1（重开 TUI 窗口的只读恢复态）：已绑定 windowIdentity 的 opencode 会话在
  // sessions 里找不到活匹配（原窗关闭）时，不再退出详情，而是保留旧 session 对象
  // 继续挂载，并置 true 让面板只呈现「原窗口已关闭」+ 逐窗重选入口。旧锚/旧窗口
  // 内容保持原 windowIdentity 命名空间，绝不与新窗混用。活匹配回来（用户重选
  // 成功后同 id + 新 windowIdentity 的 live 行出现）即清除；返回看板也清除。
  const [windowDetached, setWindowDetached] = useState(false);
  // 失联只淘汰原窗口的读取，避免邻窗的失联同时清掉其它工作区的预览。
  const [windowReadEpochs, setWindowReadEpochs] = useState<Record<string, number>>({});
  const nextWindowReadEpoch = useRef(0);
  // 用户显式重选成功后由面板回调：当拍 sessions 里可能还没有新窗的 live 行，
  // 记下目标 windowIdentity，下一拍 handleSessionsChanged 据此从 selected.id 的
  // 行里找新窗替换（找不到则保持 detached 等下一拍，绝不按裸 SID 静默切换）。
  const detachedRebindRef = useRef<string | null>(null);
  // 历史会话区（spec §10.1）：historyOpen = 历史工作区开关。列表/详情选择由
  // ArchiveWorkspace 自持（宽屏并排、窄屏列表→详情→返回），查看与恢复都不离开历史区
  const [historyOpen, setHistoryOpen] = useState(false);
  // ===== T06：工作区布局状态 =====
  const [layoutState, setLayoutState] = useState<WorkspaceLayoutState>(() => ({
    tier: initialTier(),
    layout: "a",
    manual: false,
    boardWidth: null,
    readingReturn: null,
  }));
  const [layoutMenuOpen, setLayoutMenuOpen] = useState(false);
  /** C11：仅看板（layout a）时 App 顶栏隐藏，看板齿轮菜单可打开同一套布局组合。 */
  const [boardLayoutMenuOpen, setBoardLayoutMenuOpen] = useState(false);
  /** T07：远程设置是工作区内的独立页面层（覆盖层，不卸载 Board / SessionDetail） */
  const [settingsOpen, setSettingsOpen] = useState(false);
  /** C11：对话顶栏两个直达快捷键——过程开关信号与刷新信号（自增触发）。 */
  const [processToggleSignal, setProcessToggleSignal] = useState(0);
  const [refreshSignal, setRefreshSignal] = useState(0);
  const [processControl, setProcessControl] = useState<{
    available: boolean;
    allCollapsed: boolean;
  } | null>(null);
  const remotePreferences = useSyncExternalStore(
    subscribeRemotePreferences,
    currentRemotePreferences,
    currentRemotePreferences
  );
  /** UI-2：界面大小只写根元素 data-ui-scale（mobile.css 换成 --cb-ui-scale）。
   *  正文不读它，阅读档与界面档互不叠乘。 */
  useEffect(() => {
    applyRemoteUiScale(remotePreferences.uiScale);
  }, [remotePreferences.uiScale]);
  /** UI-2：页面实际根字号（系统大字 × 界面百分比）。栏位最低宽、分隔条与键盘步长
   *  都按它换算，界面放大时随控件一起增长；意图上只依赖 CSS 实际可用宽度。 */
  const [rootFontPx, setRootFontPx] = useState(readRootFontSizePx);
  useEffect(() => {
    // applyRemoteUiScale 的 effect 在前：先落 data-ui-scale，再读计算后的根字号。
    const next = readRootFontSizePx();
    setRootFontPx((prev) => (prev === next ? prev : next));
  }, [remotePreferences.uiScale]);
  /** T06 修复：发送区阻断/失败/结果未知（由 SessionDetail 的 composer 上报） */
  const [conversationAttention, setConversationAttention] = useState(false);
  /** R08：创建请求跟踪归 App 所有，Sheet 开关/卸载不丢原请求；换主机立即作废。 */
  const [createRequestActive, setCreateRequestActive] = useState(false);
  const workspaceGridRef = useRef<HTMLDivElement>(null);
  const layoutMenuRef = useRef<HTMLDivElement>(null);
  const layoutTriggerRef = useRef<HTMLButtonElement>(null);
  /** T07：设置入口（关闭设置时焦点归位） */
  const settingsTriggerRef = useRef<HTMLButtonElement>(null);
  /** ResizeObserver / window resize 回调读取最新选中态（回调本身保持稳定） */
  const selectedRef = useRef<Session | null>(selected);
  useEffect(() => {
    selectedRef.current = selected;
  }, [selected]);

  // ===== T05：会话级工作区状态（草稿 / 阅读锚点 / 预览目标 / 文件筛选） =====
  // store 生命周期 = App 生命周期：返回看板、切 A→B→A、打开/关闭局部预览都不销毁
  // 会话状态；F05 起键按「配对 origin + 已核实主机身份 + 工具:会话」隔离：
  // - 同一地址换绑另一台主机（name|platform 不同）绝不共享选中/草稿/预览；
  // - 主机身份未确认时 scope 落到 `unconfirmed`，不恢复任何已记录主机的状态；
  // - 配对失效由 handleUnpaired 直接换掉 store 实例，旧组件迟到写入只落旧 store。
  const [workspaceStore, setWorkspaceStore] = useState(createWorkspaceStore);
  const workspaceScope = `${workspaceOrigin}|${hostIdentity ?? "unconfirmed"}`;
  const activeWorkspaceKey = selected === null ? null : workspaceKey(workspaceScope, selected);
  const [windowHeader, setWindowHeader] = useState<WindowHeader | null>(null);
  const header = windowHeader?.key === activeWorkspaceKey ? windowHeader : null;
  const windowScoped = selected?.windowIdentity !== undefined;
  const headerTitle = selected && displaySessionTitle(selected, i18n.t);
  const headerProject =
    header?.project ||
    selected?.projectName ||
    (windowScoped ? i18n.t("mobile.status.windowLabel", { pid: selected?.pid }) : "");
  const windowUnknown =
    windowDetached || (header?.unknown ?? (selected !== null && unknownWindow(selected)));
  const subscribeWorkspace = useCallback(
    (onChange: () => void) => {
      if (activeWorkspaceKey === null) return () => {};
      return workspaceStore.subscribe(activeWorkspaceKey, onChange);
    },
    [activeWorkspaceKey, workspaceStore]
  );
  const getWorkspaceSnapshot = useCallback(() => {
    if (activeWorkspaceKey === null) return EMPTY_WORKSPACE_STATE;
    return workspaceStore.get(activeWorkspaceKey);
  }, [activeWorkspaceKey, workspaceStore]);
  // 未选中会话时返回模块级冻结空快照（引用稳定，避免 useSyncExternalStore 循环）
  const workspaceSnapshot = useSyncExternalStore(
    subscribeWorkspace,
    getWorkspaceSnapshot,
    getWorkspaceSnapshot
  );
  const updateWorkspace = useCallback(
    (patch: WorkspacePatch) => {
      if (activeWorkspaceKey === null) return;
      workspaceStore.update(activeWorkspaceKey, patch);
    },
    [activeWorkspaceKey, workspaceStore]
  );
  // F04：草稿专用入口——回调按「当前 key」绑定（旧 composer 卸载后其闭包里仍持有
  // 当时那次渲染的回调，自然指向 A 的 key），但版本比较由 store 在调用时现读现判，
  // 不依赖任何组件内 ref。A 的迟到回执因此碰不到 B 的草稿，也清不掉重挂后新输入。
  const setWorkspaceDraft = useCallback(
    (value: string | ((prev: string) => string)) => {
      if (activeWorkspaceKey === null) return;
      workspaceStore.setDraft(activeWorkspaceKey, value);
    },
    [activeWorkspaceKey, workspaceStore]
  );
  const clearSubmittedWorkspaceDraft = useCallback(
    (submittedVersion: number) => {
      if (activeWorkspaceKey === null) return;
      workspaceStore.clearDraftIfVersion(activeWorkspaceKey, submittedVersion);
    },
    [activeWorkspaceKey, workspaceStore]
  );
  // C07：附件批次与未决 Codex 发送身份同样按「当前 key」绑定；旧组件卸载后的
  // 迟到回调只会写它当时的 key，不会碰新会话的批次/动作。
  const setWorkspaceAttachments = useCallback(
    (value: PendingAttachment[] | ((prev: PendingAttachment[]) => PendingAttachment[])) => {
      if (activeWorkspaceKey === null) return;
      workspaceStore.setAttachments(activeWorkspaceKey, value);
    },
    [activeWorkspaceKey, workspaceStore]
  );
  const clearSubmittedWorkspaceAttachments = useCallback(
    (ids: readonly string[]) => {
      if (activeWorkspaceKey === null) return;
      workspaceStore.clearSubmittedAttachments(activeWorkspaceKey, ids);
    },
    [activeWorkspaceKey, workspaceStore]
  );
  const workspaceSendBinding = useMemo(
    () =>
      activeWorkspaceKey === null
        ? undefined
        : bindWorkspaceSend(workspaceStore, activeWorkspaceKey),
    [activeWorkspaceKey, workspaceStore]
  );
  const setWorkspacePendingSend = useCallback(
    (pending: WorkspacePendingSend | null) => {
      if (activeWorkspaceKey === null) return;
      workspaceStore.setPendingSend(activeWorkspaceKey, pending);
    },
    [activeWorkspaceKey, workspaceStore]
  );

  // ===== T06：容器宽度 + 当前栏位度量 → 自动档位 =====
  // 量**实际工作区内容宽度**：ResizeObserver 直接消费 entry.contentRect.width，
  // window.resize 回退 documentElement.clientWidth（不含滚动条），无布局环境再回退
  // innerWidth。真实外层宽度跨档才按阅读优先接管；同宽通知只更新界面倍率造成的
  // 档位变化，不改写 raw 手选。全部用 CSS 可用宽度（不读 devicePixelRatio）。
  const readWorkspaceWidth = useCallback((): number => {
    const el = workspaceGridRef.current;
    if (el !== null && el.clientWidth > 0) return el.clientWidth;
    if (typeof document !== "undefined") {
      const viewportWidth = document.documentElement.clientWidth;
      if (viewportWidth > 0) return viewportWidth;
    }
    return typeof window === "undefined" ? 0 : window.innerWidth;
  }, []);

  const readWorkspaceFit = useCallback(
    () => ({
      containerWidth: readWorkspaceWidth(),
      metrics: workspacePaneMetrics(readRootFontSizePx()),
    }),
    [readWorkspaceWidth]
  );
  const readWorkspaceTier = useCallback(() => {
    const fit = readWorkspaceFit();
    return resolveWidthTier(fit.containerWidth, DEFAULT_LAYOUT_THRESHOLDS, fit.metrics);
  }, [readWorkspaceFit]);

  /** 工作区实测宽度（甲栏拖动限幅要按容器当前宽现算） */
  const [workspaceWidth, setWorkspaceWidth] = useState(0);
  const workspaceWidthRef = useRef(0);

  /** 应用一次实测宽度。0 / 非有限值（隐藏容器、旧内核）不参与判定，避免把 0
   *  误读成单栏档导致布局抖动。重复的同宽通知可能来自界面倍率或高度变化：
   *  此时只同步档位，raw 组合由 effectiveLayout 按实际空间临时降档。 */
  const applyWorkspaceWidth = useCallback((width: number) => {
    if (!Number.isFinite(width) || width <= 0) return;
    const previousWidth = workspaceWidthRef.current;
    const outerWidthChanged = previousWidth !== width;
    workspaceWidthRef.current = width;
    setWorkspaceWidth(width);
    const nextFont = readRootFontSizePx();
    setRootFontPx((prev) => (prev === nextFont ? prev : nextFont));
    const next = resolveWidthTier(width, DEFAULT_LAYOUT_THRESHOLDS, workspacePaneMetrics(nextFont));
    setLayoutState((prev) => {
      if (prev.tier === next) return prev;
      if (!outerWidthChanged && previousWidth > 0) return { ...prev, tier: next };
      const resolved = resolveResizeLayout(
        { layout: prev.layout, tier: prev.tier, manual: prev.manual },
        next,
        selectedRef.current !== null,
        // 「仅详情」阅读跨档保持丙（原全屏阅读保护的等价承接）
        prev.layout === "c"
      );
      return {
        ...prev,
        tier: next,
        layout: resolved.layout,
        manual: resolved.manual,
        // 真实外层宽度跨档时清除非仅详情阅读的临时返回记录（如 ab→bc），防止 2→3→2 往返后恢复失效旧布局。
        readingReturn: prev.layout === "c" ? prev.readingReturn : null,
      };
    });
  }, []);

  // 界面倍率或系统大字改变实际栏位度量时，档位须反映当前可容纳栏数；但这不是
  // 外层宽度跨档，所以只更新 tier，绝不用自动阅读组合覆盖 raw 手选。
  useEffect(() => {
    const fit = readWorkspaceFit();
    if (!Number.isFinite(fit.containerWidth) || fit.containerWidth <= 0) return;
    const next = resolveWidthTier(
      fit.containerWidth,
      DEFAULT_LAYOUT_THRESHOLDS,
      workspacePaneMetrics(rootFontPx)
    );
    setLayoutState((prev) => (prev.tier === next ? prev : { ...prev, tier: next }));
  }, [readWorkspaceFit, rootFontPx]);

  const measureTier = useCallback(() => {
    applyWorkspaceWidth(readWorkspaceWidth());
  }, [applyWorkspaceWidth, readWorkspaceWidth]);

  useEffect(() => {
    const el = workspaceGridRef.current;
    measureTier();
    const Observer = typeof ResizeObserver !== "undefined" ? ResizeObserver : null;
    const observer =
      Observer !== null && el !== null
        ? new Observer((entries) => {
            const entry = entries[0];
            // RO 的 contentRect 就是工作区内容宽度：直接消费，避免回调里再读一次
            // 尚未落定的 clientWidth（跨档接管必须即时，不允许吃到旧宽度）。
            if (entry !== undefined) applyWorkspaceWidth(entry.contentRect.width);
          })
        : null;
    if (el !== null) observer?.observe(el);
    window.addEventListener("resize", measureTier);
    return () => {
      observer?.disconnect();
      window.removeEventListener("resize", measureTier);
    };
  }, [applyWorkspaceWidth, measureTier, paired]);

  /** 关闭布局菜单；restoreFocus=true 时把焦点送回触发按钮（Escape / 选择项）。 */
  const closeLayoutMenu = useCallback((restoreFocus = false) => {
    setLayoutMenuOpen(false);
    if (restoreFocus) layoutTriggerRef.current?.focus();
  }, []);

  /** T07：打开远程设置（先收起布局菜单，避免两层浮层叠加） / 返回工作区 */
  const settingsReturnFocusRef = useRef<HTMLElement | null>(null);
  const boardSettingsTriggerRef = useRef<HTMLButtonElement>(null);
  const pairTitleRef = useRef<HTMLHeadingElement>(null);
  const workspaceShellRef = useRef<HTMLDivElement>(null);
  const focusPairAfterUnpairRef = useRef(false);
  const settingsContextLostRef = useRef(false);
  const openSettings = useCallback((returnFocus?: HTMLElement | null) => {
    settingsReturnFocusRef.current = returnFocus ?? settingsTriggerRef.current;
    setLayoutMenuOpen(false);
    setSettingsOpen(true);
  }, []);
  const closeSettings = useCallback(() => setSettingsOpen(false), []);
  // 关闭设置后把焦点还给入口按钮（打开时的初始焦点由 RemoteSettings 自己负责）
  const settingsWasOpenRef = useRef(false);
  useEffect(() => {
    if (settingsOpen) {
      settingsWasOpenRef.current = true;
      return;
    }
    if (settingsWasOpenRef.current) {
      settingsWasOpenRef.current = false;
      const target = settingsReturnFocusRef.current;
      settingsReturnFocusRef.current = null;
      const candidates = settingsContextLostRef.current
        ? [paired === false ? pairTitleRef.current : boardSettingsTriggerRef.current]
        : [target, settingsTriggerRef.current];
      settingsContextLostRef.current = false;
      for (const candidate of candidates) {
        if (!candidate?.isConnected) continue;
        candidate.focus();
        if (document.activeElement === candidate) break;
      }
    }
  }, [settingsOpen, paired]);
  useEffect(() => {
    if (paired === false && focusPairAfterUnpairRef.current) {
      focusPairAfterUnpairRef.current = false;
      pairTitleRef.current?.focus();
    }
  }, [paired]);

  // 布局菜单：点击外部或 Escape 关闭（触屏/键盘同一入口）；Escape 焦点归位
  useEffect(() => {
    if (!layoutMenuOpen) return;
    const onPointerDown = (event: PointerEvent) => {
      const menu = layoutMenuRef.current;
      if (menu !== null && !menu.contains(event.target as Node)) closeLayoutMenu(false);
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") closeLayoutMenu(true);
    };
    document.addEventListener("pointerdown", onPointerDown);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      document.removeEventListener("pointerdown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown);
    };
  }, [closeLayoutMenu, layoutMenuOpen]);

  // 独立看板的布局弹层同样支持 Escape 与焦点归还，避免键盘用户被遮罩困住。
  useEffect(() => {
    if (!boardLayoutMenuOpen) return;
    document
      .querySelector<HTMLElement>('[data-testid="board-layout-menu"] [aria-pressed="true"]')
      ?.focus();
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      setBoardLayoutMenuOpen(false);
      document.querySelector<HTMLElement>('[data-testid="board-layout-open"]')?.focus();
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [boardLayoutMenuOpen]);

  // ===== T06：布局状态机动作 =====
  const hasSelection = selected !== null;

  // 语言切换时 App 顶栏与布局菜单的 i18n 文案需即时刷新：App 是无父级订阅者的
  // 顶层组件，Board 内的切换只重渲染 Board；这里订阅 languageChanged 触发重渲染。
  const language = useSyncExternalStore(
    useCallback((onChange: () => void) => {
      i18n.on("languageChanged", onChange);
      return () => i18n.off("languageChanged", onChange);
    }, []),
    () => i18n.language,
    () => i18n.language
  );

  /** 用户手选六种组合之一（跨档规则由宽度变化路径处理；手选本身固定当前档） */
  const chooseLayout = useCallback(
    (layout: WorkspaceLayout) => {
      if (
        layout === "c" &&
        selectedRef.current !== null &&
        readWorkspaceTier() === 1 &&
        window.history.state?.tuvisPane !== "detail"
      ) {
        window.history.pushState({ ...window.history.state, tuvisPane: "detail" }, "");
      }
      setLayoutState((prev) => ({
        ...prev,
        layout,
        manual: true,
        // 进入「仅详情」记录进入前组合：跨档保持丙，返回时按同档/跨档规则还原
        readingReturn:
          layout === "c" && prev.layout !== "c"
            ? { layout: prev.layout, tier: prev.tier, manual: prev.manual }
            : layout === "c"
              ? prev.readingReturn
              : null,
      }));
      closeLayoutMenu(true);
    },
    [closeLayoutMenu, readWorkspaceTier]
  );

  /** 乙隐藏时的待处理提示入口：确保对话（乙）可见 */
  const showConversation = useCallback(() => {
    setLayoutState((prev) => ({
      ...prev,
      layout: layoutWithConversation(prev.layout, prev.tier),
      manual: true,
    }));
  }, []);

  /** SessionDetail 请求显示丙（点文件链接/子代理/文件面板）。
   *  UI-2 返修：按**当前实际可用宽**判断，而不是原布局+固定档位：
   *  并排放不下（如 1080 CSS px + 界面 125%）就进入「仅详情」（丙），
   *  并记录进入前组合供返回恢复；阅读锚点由常驻 SessionDetail/工作区状态保留。 */
  const requestDetail = useCallback(() => {
    if (
      selectedRef.current !== null &&
      typeof window !== "undefined" &&
      readWorkspaceTier() === 1 &&
      window.history.state?.tuvisPane !== "detail"
    ) {
      window.history.pushState({ ...window.history.state, tuvisPane: "detail" }, "");
    }
    setLayoutState((prev) => {
      if (selectedRef.current === null) return prev;
      // 点击时现读根字号（界面百分比/系统大字已落到 DOM）；宽度用实测值。
      // 不在回调里吃渲染期快照，避免「界面刚切 125% 就点链接」的时序窗口。
      const grid = workspaceGridRef.current;
      const width =
        grid !== null && grid.clientWidth > 0
          ? grid.clientWidth
          : typeof window === "undefined"
            ? 0
            : window.innerWidth;
      const metrics = workspacePaneMetrics(readRootFontSizePx());
      // 丙**实际可见**（含按空间降档后的乙丙）时不再改布局；不能只看手选 raw
      // 布局：1080/125% 时 raw 仍是乙丙，但实际只显示乙。
      const effective =
        width > 0 ? downgradeLayoutForSpace(prev.layout, width, metrics) : prev.layout;
      if (layoutIncludes(effective, "c")) return prev;
      const requested = layoutWithDetail(prev.layout, prev.tier);
      let next = requested;
      if (width > 0 && !layoutFits(next, width, metrics)) {
        // 先试空间降档（甲乙丙→乙丙）；仍放不下乙+丙并排 → 仅详情。
        const fallback = downgradeLayoutForSpace(next, width, metrics);
        next = fallback === "a" || fallback === "b" ? "c" : fallback;
      }
      if (next === prev.layout) return prev;
      const readingReturn =
        next === "c" || (prev.layout === "ab" && next === "bc")
          ? { layout: prev.layout, tier: prev.tier, manual: prev.manual }
          : prev.readingReturn;
      return { ...prev, layout: next, manual: true, readingReturn };
    });
  }, [readWorkspaceTier]);

  /** SessionDetail 主动收起丙：甲乙临时开文件形成的乙丙，在同档且用户未另选时恢复甲乙。 */
  const hideDetail = useCallback(() => {
    setLayoutState((prev) => {
      const returned = prev.readingReturn;
      if (prev.layout === "bc" && returned?.layout === "ab" && returned.tier === prev.tier) {
        return {
          ...prev,
          layout: "ab",
          manual: returned.manual,
          readingReturn: null,
        };
      }
      const next = layoutWithoutDetail(prev.layout);
      if (next === prev.layout) return prev;
      return { ...prev, layout: next, manual: true, readingReturn: null };
    });
  }, []);

  /** 选中会话：从首页/手选甲进入 → 按当前档位给默认组合；工作区内换会话保留手选。
   *  F05：主机身份未确认前不得打开会话——工作区状态与偏好都还没有可归属的
   *  「已核实主机」scope，先保守停在看板（等 /host 载荷到达）。 */
  const handleOpenSession = useCallback(
    (session: Session) => {
      if (hostIdentityRef.current === null) {
        // 主机身份未确认：不打开、不发详情请求；给出可见原因（不静默死点）
        toast.error(i18n.t("mobile.workspace.hostIdentityPending"));
        return;
      }
      selectedRef.current = session;
      detachedRebindRef.current = null;
      setWindowDetached(session.windowDisconnected === true);
      setSelected(session);
      setConversationAttention(false);
      // 入场按点击当下的实际容器与根字号复核，不能沿用固定 880/1200 或旧倍率快照。
      const fit = readWorkspaceFit();
      const entryTier = resolveWidthTier(
        fit.containerWidth,
        DEFAULT_LAYOUT_THRESHOLDS,
        fit.metrics
      );
      // T09：窄屏工作区压入一条历史记录，系统 Back 走丙→乙→甲（不直接退出页面）。
      if (typeof window !== "undefined" && entryTier === 1) {
        try {
          window.history.pushState({ tuvisWorkspace: session.id }, "");
        } catch {
          /* 历史 API 不可用：保持既有页内返回 */
        }
      }
      setLayoutState((prev) => {
        if (prev.layout !== "a")
          return prev.tier === entryTier ? prev : { ...prev, tier: entryTier };
        return {
          ...prev,
          tier: entryTier,
          layout: resolveEntryLayout(entryTier, fit),
          manual: false,
        };
      });
    },
    [readWorkspaceFit]
  );

  // ===== F05：配对失效 / 主机身份切换时的上下文作废 =====
  /** 作废当前主机的全部工作区上下文：清选中（回看板/配对页）、关闭设置/历史/
   *  布局菜单（新建面板在 Board 内，随外壳卸载一并消失）、布局回甲，并把
   *  workspace store 换成全新实例——旧 SessionDetail 卸载后在途回执的闭包只
   *  持有旧 store，迟到写入碰不到下一台主机。 */
  const resetWorkspaceForNewHost = useCallback(() => {
    if (settingsWasOpenRef.current) settingsContextLostRef.current = true;
    selectedRef.current = null;
    detachedRebindRef.current = null;
    setWindowDetached(false);
    setSelected(null);
    setCreateRequestActive(false);
    setConversationAttention(false);
    setSettingsOpen(false);
    setHistoryOpen(false);
    setLayoutMenuOpen(false);
    setLayoutState((prev) => ({
      ...prev,
      layout: "a",
      manual: false,
      readingReturn: null,
    }));
    setWorkspaceStore(createWorkspaceStore());
    setWindowReadEpochs({});
  }, []);

  // onPaired 双通道复用（PairPage 手动配对成功 / Board 首拍探测成功）：
  // Board 侧一次挂载只发一次，重复置 true 时 React 对相同值自动 bail out，无谓重渲染可忽略
  const onPaired = useCallback(() => {
    pairStatusSeqRef.current += 1;
    // F05 修复轮 3：只有从「非配对 / 新配对」进入才开新代际；同一配对内的重复
    // onPaired（Board 重渲染/幂等回调）不得打断在途归档/SSE 收尾。
    if (pairedRef.current !== true) advancePairingEpoch();
    pairedRef.current = true;
    setPaired(true);
  }, []);
  const revokePairing = useCallback(() => {
    pairStatusSeqRef.current += 1;
    focusPairAfterUnpairRef.current =
      workspaceShellRef.current?.contains(document.activeElement) === true;
    advancePairingEpoch();
    rememberConfirmedHostId(null);
    pairedRef.current = false;
    setBoardProbeEnabled(false);
    setPendingApproval(false);
    setPaired(false);
    resetWorkspaceForNewHost();
    hostIdentityRef.current = null;
    setHostIdentity(null);
    setRemotePreferencesScope(REMOTE_PREFERENCES_PENDING_SCOPE);
    applyRemoteTheme();
  }, [resetWorkspaceForNewHost]);
  const enterPendingApproval = useCallback(() => {
    setSelected(null);
    setHistoryOpen(false);
    setPendingApproval(true);
    pairedRef.current = false;
    setPaired(false);
  }, []);
  /** 配对失效（403）：除了回配对页，还必须先用最小 /pair/status 区分
   *  「待本机批准（保 Cookie 与草稿）」与「真吊销（清空上下文回 PIN）」。
   *  `epoch`：调用方发起 403 判定时捕获的配对代际；迟到回调（B 已配对）直接忽略。 */
  const handleUnpaired = useCallback(
    (epoch: number) => {
      if (!isPairingEpochCurrent(epoch)) return;
      const seq = ++pairStatusSeqRef.current;
      void (async () => {
        try {
          const status = await Promise.race([
            fetchPairStatus(),
            new Promise<never>((_, reject) =>
              setTimeout(() => reject(new Error("pair_status_timeout")), 5000)
            ),
          ]);
          if (!isPairingEpochCurrent(epoch) || pairStatusSeqRef.current !== seq) return;
          if (status.state === "paired" && !status.approved) {
            enterPendingApproval();
            return;
          }
          if (status.state === "paired" && status.approved) {
            setPendingApproval(false);
            pairedRef.current = true;
            setPaired(true);
            return;
          }
          if (status.state === "unpaired" || status.state === "unsupported") {
            revokePairing();
            return;
          }
          enterPendingApproval();
        } catch {
          if (!isPairingEpochCurrent(epoch) || pairStatusSeqRef.current !== seq) return;
          enterPendingApproval();
        }
      })();
    },
    [enterPendingApproval, revokePairing]
  );
  /** Board 的 /host 载荷到达（或身份变化）：切换到「origin + 指纹」的隔离 scope。
   *  null→首个指纹是正常配对确认，不打断正在进行的归档/SSE 收尾；
   *  已确认的 A→B 则必须推进 pairing epoch 并作废旧上下文，阻止旧写回执落入 B。
   *  paired=false 期间忽略迟到响应（旧 Board 卸载竞态）。 */
  const handleHostIdentity = useCallback(
    (fingerprint: string | null) => {
      if (pairedRef.current === false) return;
      // C04 / R05：空指纹 = 身份未确认。归一成 `null`，绝不产生 `""` 或
      // `${origin}|` 这种脏 scope（那会被当成一台名叫空串的主机）。
      const next = typeof fingerprint === "string" ? fingerprint.trim() : "";
      if (next === "") {
        // 已确认的身份退化为未确认：必须作废它（推进代际、重置工作区、
        // 退回 pending scope），否则 A 的会话/偏好仍被当成可写。
        if (hostIdentityRef.current !== null) {
          advancePairingEpoch();
          resetWorkspaceForNewHost();
          hostIdentityRef.current = null;
          setHostIdentity(null);
          setRemotePreferencesScope(REMOTE_PREFERENCES_PENDING_SCOPE);
          applyRemoteTheme();
        }
        return;
      }
      if (hostIdentityRef.current === next) return;
      if (hostIdentityRef.current !== null) {
        // 首次身份确认不打断在途操作；已确认的 A→B 必须同时作废旧回执。
        advancePairingEpoch();
        resetWorkspaceForNewHost();
      }
      hostIdentityRef.current = next;
      setHostIdentity(next);
      const hostScope = remotePreferencesHostScope(workspaceOrigin, next);
      setRemotePreferencesScope(hostScope);
      // 只应用主题（.dark + data-skin），绝不写偏好：迁移/读取由 scope 决定
      applyRemoteTheme();
    },
    [resetWorkspaceForNewHost, workspaceOrigin]
  );

  // 主机身份未确认前：远程偏好只读中性 pending（不读本 origin 下 A 的槽位/旧镜像），
  // 并把主题校正到该 scope。已在确认后（含 StrictMode 双跑）不重复覆盖。
  useEffect(() => {
    if (hostIdentityRef.current !== null) return;
    setRemotePreferencesScope(REMOTE_PREFERENCES_PENDING_SCOPE);
    applyRemoteTheme();
  }, []);
  // 同批内失联又复联时，最终展示仍是原窗，但批次前发起的读取已不能授权。
  // 只保留最新已接收全量快照里的在场窗口。消失即丢弃代次；即便用户正在看
  // 其它窗口，原窗再次出现也拿到新代次。相同快照复用状态，历史窗口不积累。
  const handleAcceptedSnapshot = useCallback((sessions: Session[]) => {
    const live = new Set(
      sessions
        .filter(
          (row) => row.agentType === "opencode" && row.windowIdentity && !row.windowDisconnected
        )
        .map(sessionIdentityKey)
    );
    const epoch = ++nextWindowReadEpoch.current;
    setWindowReadEpochs((previous) => {
      if (
        Object.keys(previous).length === live.size &&
        [...live].every((key) => previous[key] !== undefined)
      )
        return previous;
      return Object.fromEntries([...live].map((key) => [key, previous[key] ?? epoch]));
    });
  }, []);
  // Board 每拍数据上报（回调引用稳定）：按会话身份找回活会话替换 selected。
  // 已绑定窗口下卡保留只读详情，不拿旧快照或同 SID 的兄弟窗口补位。
  // 字段全等 → 复用旧引用（React bail out，零重渲染）
  const handleSessionsChanged = useCallback((sessions: Session[]) => {
    const prev = selectedRef.current;
    if (prev === null) return;
    // B1：重选成功后记下的目标 windowIdentity 只用于「同 id + 该新窗」的精确匹配，
    // 绝不退化成「同 SID 任意窗」——找不到就保持 detached 等下一拍。
    const reboundWindow = detachedRebindRef.current;
    const live = sessions.find(
      (s) =>
        !s.windowDisconnected &&
        s.agentType === prev.agentType &&
        s.id === prev.id &&
        (s.agentType !== "opencode" ||
          (reboundWindow !== null
            ? s.windowIdentity === reboundWindow
            : (s.windowIdentity === prev.windowIdentity &&
                (prev.windowIdentity !== undefined ||
                  (typeof windowGeneration(prev) === "string" &&
                    s.pid === prev.pid &&
                    windowGeneration(s) === windowGeneration(prev)) ||
                  (windowGeneration(prev) === undefined &&
                    windowGeneration(s) === undefined &&
                    sessions.filter((row) => row.agentType === "opencode" && row.id === prev.id)
                      .length === 1 &&
                    s.pid === prev.pid))) ||
              // 扫描行只升级到同一进程代际的原生行，PID 相同不排除进程已被替换。
              (prev.windowIdentity === undefined &&
                s.windowIdentity !== undefined &&
                s.pid === prev.pid &&
                typeof windowGeneration(prev) === "string" &&
                windowGeneration(s) === windowGeneration(prev)))) &&
        (s.agentType !== "dsh" ||
          (prev.dshInstanceId !== undefined && s.dshInstanceId === prev.dshInstanceId))
    );
    if (live !== undefined) {
      // 活匹配出现（含重选后的新窗 live 行）：更新为 live 并清除 detached。
      detachedRebindRef.current = null;
      setWindowDetached(false);
      selectedRef.current = live;
      if (!shallowEqualSession(live, prev)) setSelected(live);
      return;
    }
    if (
      prev.agentType === "opencode" &&
      (prev.windowIdentity !== undefined || typeof windowGeneration(prev) === "string")
    ) {
      // 原窗已关闭但可能重开：保留 prev 继续挂载（只读恢复），不再退出详情。
      setWindowDetached(true);
      return;
    }
    // 非绑定窗会话保持既有行为（无匹配即留在原对象，不特别处理）。
  }, []);
  /** B1：面板逐窗重选成功后回调——记下目标 windowIdentity，等下一拍 sessions 里
   *  出现「同 id + 新窗」的 live 行再替换 selected（找不到则保持 detached 等下一拍）。
   *  绝不按裸 SID 静默切换，也不在这里主动改 selected。 */
  const onWindowIdentityChanged = useCallback((newWindowIdentity: string) => {
    detachedRebindRef.current = newWindowIdentity;
  }, []);
  // 返回看板：清空选中、布局回甲；Board 全程常驻挂载（仅 hidden 切换），
  // 会话数据与滚动位置原生保留（对齐 paired!=='false' 的既有 hidden 模式）
  const onBackToBoard = useCallback(() => {
    selectedRef.current = null;
    detachedRebindRef.current = null;
    setWindowDetached(false);
    setSelected(null);
    setConversationAttention(false);
    setLayoutState((prev) => ({
      ...prev,
      layout: "a",
      manual: false,
      readingReturn: null,
    }));
  }, []);
  /** 工作区返回（统一返回路径）：丙 → 乙；其余 → 看板（甲）。
   *  手机因此保留 丙 → 乙 → 甲 的逐级返回，桌面/首页仍是一步回看板。
   *  「仅详情”（丙）承接独立阅读与返回，不再有全屏层。 */
  const handleWorkspaceBack = useCallback(() => {
    closeLayoutMenu(false);
    if (layoutState.layout === "c") {
      setLayoutState((prev) => {
        const returned = prev.readingReturn;
        if (returned === null) {
          // 从文件/子代理入口自动进入的丙：返回对话（既有移动返回路径）
          return { ...prev, layout: "b", manual: true };
        }
        const resolved = resolveResizeLayout(returned, prev.tier, true, false);
        return {
          ...prev,
          layout: resolved.layout,
          manual: resolved.manual,
          readingReturn: null,
        };
      });
      return;
    }
    onBackToBoard();
  }, [closeLayoutMenu, layoutState.layout, onBackToBoard]);
  // T09：系统 Back（Android/PWA）在窄屏接统一返回路径：丙→乙→甲。
  // 组件全程常驻挂载，切布局不重建会话/阅读位置/草稿/预览片段。
  useEffect(() => {
    if (selected === null) return;
    const onPopState = () => {
      handleWorkspaceBack();
    };
    window.addEventListener("popstate", onPopState);
    return () => window.removeEventListener("popstate", onPopState);
  }, [selected, handleWorkspaceBack]);

  // 历史入口回调稳定化（BoardView 是 memo 边界，内联函数会破坏 memo 收益）
  const onOpenHistory = useCallback(() => {
    if (hostIdentityRef.current === null) {
      // 历史入口与历史详情共用身份门：未确认主机不发归档/消息读请求
      toast.error(i18n.t("mobile.workspace.hostIdentityPending"));
      return;
    }
    setLayoutMenuOpen(false);
    setHistoryOpen(true);
  }, []);

  // ===== UI-2：栏位度量、有效组合与甲栏宽度（2026-12-02）=====
  // 甲/乙/丙各自最低可用宽 + 实际分隔条（随界面百分比与系统大字增长）共同限幅；
  // 容器实际可用宽度不足时逐级呈现降档（不写回手选状态），恢复后手选组合自动回来。
  // 内部拖动不改外层档位；界面百分比变化不再用固定 8px 抵消。
  const paneMetrics = useMemo(() => workspacePaneMetrics(rootFontPx), [rootFontPx]);
  const boardTierForRange: 2 | 3 = layoutState.layout === "abc" ? 3 : 2;
  const boardRange = boardPaneWidthRange(workspaceWidth, boardTierForRange, paneMetrics);
  const effectiveLayout = downgradeLayoutForSpace(layoutState.layout, workspaceWidth, paneMetrics);
  /** 窄栏顶栏：隐藏重复的字号 `⋯` 入口并压缩间距，避免 320 CSS px + 界面 125%
   *  时末尾按钮出视口；字号统一归远程设置。宽栏保留 `⋯` 兼容入口。 */
  const compactBar = workspaceWidth > 0 && workspaceWidth < 640;
  const boardVisibleEffective = layoutIncludes(effectiveLayout, "a");
  const boardWidth = (() => {
    if (!boardVisibleEffective) return 0;
    const preferred =
      layoutState.boardWidth ??
      defaultBoardPaneWidth(effectiveLayout === "abc" ? "abc" : "ab", workspaceWidth, paneMetrics);
    return clampBoardPaneWidth(preferred, workspaceWidth, boardTierForRange, paneMetrics);
  })();
  const boardHandleVisible =
    boardVisibleEffective && effectiveLayout !== "a" && boardRange.draggable;

  // ===== T06：传给 SessionDetail 的呈现参数（单一实例，布局切换只改呈现） =====
  // UI-2：用**实际生效**组合（已按空间降档）而不是手选组合，避免甲乙丙降为乙丙后
  // 乙丙内部仍按三栏状态呈现。
  const presentation = useMemo<SessionDetailPresentation | undefined>(() => {
    if (!hasSelection) return undefined;
    return {
      conversation: layoutIncludes(effectiveLayout, "b"),
      detail: layoutIncludes(effectiveLayout, "c"),
    };
  }, [hasSelection, effectiveLayout]);

  const backLabel =
    effectiveLayout === "c"
      ? i18n.t("mobile.workspace.backToConversation")
      : i18n.t("mobile.detail.backToBoard");

  const bHidden = hasSelection && !layoutIncludes(effectiveLayout, "b");
  // 乙隐藏时的注意力：等待批准/答题，或对话发送区上报的阻断/失败/结果未知。
  // 注意入口本身无条件存在（顶栏 chat 钮）；这里只决定是否强调 + 横幅说明。
  const attentionActive =
    bHidden && selected !== null && (selected.status === "waiting" || conversationAttention);
  const attentionReason =
    selected !== null && selected.status === "waiting" ? "waiting" : "composer";

  // 布局菜单随实测容器宽判定：界面百分比放大后同档也可能放不下，如实禁用并给原因。
  const options = layoutOptions(
    layoutState.tier,
    hasSelection,
    workspaceWidth > 0 ? { containerWidth: workspaceWidth, metrics: paneMetrics } : undefined
  );

  const setBoardWidth = useCallback(
    (next: number) => {
      setLayoutState((prev) => ({
        ...prev,
        boardWidth: clampBoardPaneWidth(next, workspaceWidth, boardTierForRange, paneMetrics),
      }));
    },
    [boardTierForRange, paneMetrics, workspaceWidth]
  );

  // 菜单打开时把焦点放到**当前实际呈现**的组合（键盘/读屏用户不必从头 Tab；
  // 手选 abc 但空间降为 bc 时，焦点跟随实际呈现而不是禁用项）。
  useEffect(() => {
    if (!layoutMenuOpen) return;
    layoutMenuRef.current
      ?.querySelector<HTMLElement>(`[data-testid="layout-option-${effectiveLayout}"]`)
      ?.focus();
  }, [effectiveLayout, layoutMenuOpen]);

  return (
    <>
      {/* 工作区外壳（T06）：顶栏 + 六栏网格。Board 与 SessionDetail 都常驻挂载，
          布局切换只改 hidden/宽度——T05 的草稿、滚动锚点与预览目标不随栏位切换销毁。
          未配对（paired=false）时不渲染；探测中（null）在旧后端 unsupported 时才挂载 Board 完成首拍探测。 */}
      {(paired === true || (paired === null && boardProbeEnabled)) && (
        <div
          ref={workspaceShellRef}
          data-testid="workspace-shell"
          data-lang={language}
          // T07：设置页打开时背景保持挂载但不可交互（inert），关闭即移除
          inert={settingsOpen || undefined}
          className={
            paired === true && !historyOpen
              ? "flex h-dvh flex-col bg-[var(--pg)] [font-family:var(--font-ui)] text-[var(--tx)]"
              : "hidden"
          }
        >
          {/* C11：仅看板（甲）时首页顶栏由 Board 自己持有（单一顶栏）；含对话/详情
              栏时本工作区顶栏承担对话一行的返回/标题/分栏/过程/⋯。 */}
          {effectiveLayout !== "a" && (
            <header
              data-testid="workspace-bar"
              data-compact-bar={compactBar ? "true" : "false"}
              className={`workspace-bar frosted-bar relative z-[60] flex shrink-0 items-center ${
                compactBar ? "gap-1 px-1.5" : "gap-2 px-3"
              }`}
            >
              {hasSelection ? (
                <button
                  type="button"
                  data-testid="detail-back"
                  aria-label={backLabel}
                  title={backLabel}
                  onClick={handleWorkspaceBack}
                  className="shrink-0 rounded-full p-1 text-[var(--mut)] hover:bg-[var(--cb)] dark:hover:bg-[var(--btnp)]"
                >
                  <ArrowLeft size={18} />
                </button>
              ) : (
                <span className="shrink-0 text-sm font-semibold">
                  {i18n.t("mobile.workspace.barTitle")}
                </span>
              )}
              {hasSelection && selected !== null ? (
                <span className="min-w-0 flex-1 truncate text-sm font-semibold text-[var(--tx)]">
                  {headerProject}
                  {windowUnknown
                    ? ` · ${i18n.t(windowDetached ? "sessions.disconnected" : "mobile.status.windowUnknown")}`
                    : ""}
                  {headerTitle ? ` · ${headerTitle}` : ""}
                </span>
              ) : (
                <span className="min-w-0 flex-1" />
              )}
              {hasSelection && selected !== null && (
                <span
                  data-testid="workspace-status-dot"
                  aria-hidden="true"
                  className={`${
                    compactBar ? "hidden" : "inline-block"
                  } h-2 w-2 shrink-0 rounded-full ${
                    windowUnknown
                      ? "bg-[var(--mut)]"
                      : (header?.status ?? selected.status) === "waiting"
                        ? "animate-pulse bg-[var(--status-waiting)]"
                        : "bg-[var(--status-good)]"
                  }`}
                />
              )}
              {/* 乙隐藏时的常驻入口：无论是否已证明阻断，用户都能一步回到对话；
                有等待/发送阻断时加重强调并带角标。 */}
              {bHidden && (
                <button
                  type="button"
                  data-testid="open-conversation"
                  aria-label={i18n.t("mobile.workspace.waitingEnter")}
                  title={i18n.t("mobile.workspace.waitingEnter")}
                  onClick={showConversation}
                  className={`relative flex shrink-0 items-center gap-1 rounded-full px-1.5 py-1 ${
                    attentionActive
                      ? "border border-[var(--danger-edge)] bg-[var(--danger-fill)] text-[var(--status-waiting)]"
                      : "text-[var(--mut)] hover:bg-[var(--cb)] dark:hover:bg-[var(--btnp)]"
                  }`}
                >
                  <MessageSquare size={16} aria-hidden="true" />
                  <span className="hidden text-xs sm:inline">
                    {i18n.t("mobile.workspace.waitingEnter")}
                  </span>
                  {attentionActive && (
                    <span
                      data-testid="open-conversation-badge"
                      aria-hidden="true"
                      className="absolute -top-0.5 -right-0.5 h-2 w-2 rounded-full bg-[var(--status-waiting)] ring-2 ring-[var(--cbg)]"
                    />
                  )}
                </button>
              )}
              {/* 统一布局控件：六种可读组合（双栏/三栏均水平并排；「乙丙上下」与
                「全屏阅读」已由 UI-2 取消，「仅详情」承接独立阅读）。任一单栏都从
                同一入口恢复其他栏；不可用项带可见原因。窄屏顶栏只留标题与控件。 */}
              <div ref={layoutMenuRef} className="relative shrink-0">
                <button
                  ref={layoutTriggerRef}
                  type="button"
                  data-testid="layout-control"
                  aria-haspopup="dialog"
                  aria-expanded={layoutMenuOpen}
                  aria-label={i18n.t("mobile.workspace.layoutAria")}
                  onClick={() => setLayoutMenuOpen((open) => !open)}
                  title={i18n.t("mobile.workspace.layoutAria")}
                  className="ui-button h-8 w-8 p-0"
                >
                  <PanelLeft size={14} aria-hidden="true" />
                </button>
                {layoutMenuOpen && (
                  <div
                    data-testid="layout-menu"
                    role="dialog"
                    aria-modal="false"
                    aria-label={i18n.t("mobile.workspace.layoutAria")}
                    className={`z-50 max-h-[min(70vh,28rem)] overflow-y-auto overscroll-contain rounded-xl border border-[var(--stroke)] bg-[var(--cbg)] p-1.5 shadow-[0_9px_26px_var(--glass-shade)] ${
                      compactBar
                        ? "fixed top-[calc(var(--workspace-bar-h)+0.25rem)] right-1.5 left-1.5 w-auto"
                        : "absolute top-full right-0 mt-1 w-[min(17rem,calc(100vw-1.5rem))]"
                    }`}
                  >
                    {options.map((option) => {
                      const pressed = option.layout === effectiveLayout;
                      return (
                        <button
                          key={option.layout}
                          type="button"
                          data-testid={`layout-option-${option.layout}`}
                          aria-pressed={pressed}
                          disabled={!option.available}
                          onClick={() => chooseLayout(option.layout)}
                          className={`flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs ${
                            pressed
                              ? "border border-[var(--accent-edge)] bg-[var(--selected)] text-[var(--accent-label)]"
                              : "border border-transparent text-[var(--tx)] hover:bg-[var(--control-hover)]"
                          } disabled:bg-[var(--control-fill)] disabled:text-[var(--mut)]`}
                        >
                          <span className="min-w-0 flex-1 truncate">
                            {layoutLabel(option.layout)}
                          </span>
                          {option.reason !== null && (
                            <span
                              data-testid={`layout-reason-${option.layout}`}
                              className="shrink-0 text-[10px] font-medium text-[var(--status-warn)]"
                            >
                              {i18n.t(LAYOUT_REASON_KEYS[option.reason])}
                            </span>
                          )}
                          {pressed && <Check size={13} aria-hidden="true" />}
                          <LayoutThumbnail layout={option.layout} />
                        </button>
                      );
                    })}
                  </div>
                )}
              </div>
              {/* C11：过程是直达快捷键（仅对话可见时出现）：点击直接展开/收起当前可见
                来源的过程；没有可折叠内容时禁用并给可读原因。审批/待答卡和最终回复
                不在过程段内。 */}
              {layoutIncludes(effectiveLayout, "b") && hasSelection && (
                <button
                  type="button"
                  data-testid="process-toggle"
                  disabled={processControl === null || !processControl.available}
                  aria-label={
                    processControl?.allCollapsed
                      ? i18n.t("mobile.detail.expandAll")
                      : i18n.t("mobile.detail.collapseAll")
                  }
                  title={
                    processControl === null || !processControl.available
                      ? i18n.t("mobile.workspace.processUnavailable")
                      : processControl.allCollapsed
                        ? i18n.t("mobile.detail.expandAll")
                        : i18n.t("mobile.detail.collapseAll")
                  }
                  onClick={() => setProcessToggleSignal((n) => n + 1)}
                  className="ui-button shrink-0"
                >
                  {processControl?.allCollapsed ? (
                    <UnfoldVertical size={14} aria-hidden="true" />
                  ) : (
                    <FoldVertical size={14} aria-hidden="true" />
                  )}
                </button>
              )}
              {/* UI-3（设计 §9.1）：会话顶栏依次为「分栏、折叠／展开、只读刷新、设置」。
                  刷新与设置原在 `⋯` 菜单内，现提升为直达键（分栏与过程已在上方直达）。 */}
              <button
                type="button"
                data-testid="detail-refresh"
                aria-label={i18n.t("mobile.detail.refresh")}
                title={i18n.t("mobile.detail.refresh")}
                onClick={() => setRefreshSignal((n) => n + 1)}
                className="ui-button shrink-0"
              >
                <RotateCw size={14} aria-hidden="true" />
              </button>
              <button
                ref={settingsTriggerRef}
                type="button"
                data-testid="settings-open"
                aria-label={i18n.t("mobile.remoteSettings.open")}
                title={i18n.t("mobile.remoteSettings.open")}
                // UI-3：设置是顶栏直达键——关闭后焦点回落到这个按钮本身；
                // 字号等外观项统一归远程设置，顶栏不再有重复的 ⋯ 入口。
                onClick={(e) => openSettings(e.currentTarget)}
                className="ui-button shrink-0"
              >
                <Settings size={14} aria-hidden="true" />
              </button>
            </header>
          )}
          {/* 乙隐藏且有需要处理的事项（等待批准/答题，或发送阻断/失败/结果未知）：
              可发现状态提示 + 回到对话的入口。中性状态只保留顶栏 chat 钮。 */}
          {attentionActive && (
            <div
              data-testid="waiting-hint"
              data-attention-source={attentionReason}
              role="status"
              className="relative z-[60] flex shrink-0 items-center gap-2 border-b border-[var(--danger-edge)] bg-[var(--danger-fill)] px-3 py-1.5 text-xs text-[var(--status-waiting)]"
            >
              <span className="min-w-0 flex-1">
                {i18n.t(
                  attentionReason === "waiting"
                    ? "mobile.workspace.waitingHint"
                    : "mobile.workspace.blockedHint"
                )}
              </span>
              <button
                type="button"
                data-testid="waiting-enter"
                onClick={showConversation}
                className="shrink-0 rounded-full border border-[var(--danger-edge)] bg-[var(--cbg)] px-2.5 py-1 text-[var(--tx)]"
              >
                {i18n.t("mobile.workspace.waitingEnter")}
              </button>
            </div>
          )}
          <div
            ref={workspaceGridRef}
            data-testid="workspace-grid"
            data-layout={effectiveLayout}
            data-layout-requested={layoutState.layout}
            data-tier={layoutState.tier}
            data-board-width={boardVisibleEffective ? Math.round(boardWidth) : undefined}
            className="workspace-grid"
          >
            {/* 甲：看板（常驻挂载，hidden 只切换可见性）。UI-2：多栏时宽度由
              用户拖动（boardWidth）决定，夹在两侧最低可用宽度之间。 */}
            <div
              data-testid="workspace-pane-a"
              hidden={!boardVisibleEffective}
              className="workspace-pane workspace-pane-board min-h-0 min-w-0"
              style={
                boardVisibleEffective && effectiveLayout !== "a" ? { width: boardWidth } : undefined
              }
            >
              <BoardView
                onPaired={onPaired}
                onUnpaired={handleUnpaired}
                onHostIdentity={handleHostIdentity}
                onOpenSession={handleOpenSession}
                selectedSessionKey={selected === null ? null : sessionIdentityKey(selected)}
                onOpenHistory={onOpenHistory}
                onSessionsChanged={handleSessionsChanged}
                onAcceptedSnapshot={handleAcceptedSnapshot}
                createRequestActive={createRequestActive}
                onCreateRequestActiveChange={setCreateRequestActive}
                // C11：看板单一顶栏的齿轮菜单（布局直达 + 远程设置）。
                onOpenSettings={openSettings}
                settingsTriggerRef={boardSettingsTriggerRef}
                onOpenLayout={() => setBoardLayoutMenuOpen(true)}
              />
            </div>
            {/* UI-2：甲右缘分隔条（鼠标/触屏拖动 + 方向键/Home/End 调整）。
                只改甲栏像素宽，不触发外层档位切换。 */}
            {boardHandleVisible && (
              <BoardSplitHandle
                width={boardWidth}
                min={boardRange.min}
                max={boardRange.max}
                keyStep={paneMetrics.keyStep}
                onWidthChange={setBoardWidth}
                containerRef={workspaceGridRef}
              />
            )}
            {/* 乙/丙：唯一 SessionDetail 实例（切会话才按 workspaceKey 重挂；
                六种栏位只是 presentation 变化，不销毁对话/阅读状态） */}
            {paired === true && selected && activeWorkspaceKey !== null && (
              <div
                data-testid="workspace-pane-session"
                hidden={!presentation?.conversation && !presentation?.detail}
                className="flex min-h-0 min-w-0 flex-col"
              >
                <SessionDetail
                  // T05：工作区键同时作 React key——切会话时详情页局部状态（展开/滚动 DOM 等）
                  // 干净重挂，会话级状态由 App 的 store 恢复
                  key={activeWorkspaceKey}
                  session={selected}
                  windowDetached={windowDetached}
                  windowReadEpoch={windowReadEpochs[sessionIdentityKey(selected)] ?? 0}
                  onWindowIdentityChanged={onWindowIdentityChanged}
                  onBack={handleWorkspaceBack}
                  workspaceKey={activeWorkspaceKey}
                  workspace={workspaceSnapshot}
                  onWorkspaceChange={updateWorkspace}
                  onDraftChange={setWorkspaceDraft}
                  onClearSubmittedDraft={clearSubmittedWorkspaceDraft}
                  onAttachmentsChange={setWorkspaceAttachments}
                  onClearSubmittedAttachments={clearSubmittedWorkspaceAttachments}
                  onPendingSendChange={setWorkspacePendingSend}
                  workspaceSendBinding={workspaceSendBinding}
                  // C07：冻结 App 已确认的稳定 hostId 供原 ID 只读核对。
                  expectedHostId={hostIdentity ?? undefined}
                  presentation={presentation}
                  onWindowHeaderChange={setWindowHeader}
                  onRequestDetail={requestDetail}
                  onRequestConversation={showConversation}
                  onConversationAttentionChange={setConversationAttention}
                  onHideDetail={hideDetail}
                  // C11：对话顶栏直达快捷键（过程/刷新）与过程状态回报。
                  processToggleSignal={processToggleSignal}
                  onProcessControlChange={setProcessControl}
                  refreshSignal={refreshSignal}
                />
              </div>
            )}
          </div>
        </div>
      )}
      {/* C11：仅看板时 App 顶栏隐藏；看板齿轮菜单的「切换布局」在这里打开同一套
          六组合（不新增顶栏、不复制布局状态机）。 */}
      {paired === true && boardLayoutMenuOpen && (
        <div
          data-testid="board-layout-menu"
          role="dialog"
          aria-modal="true"
          aria-label={i18n.t("mobile.workspace.layoutAria")}
          className="fixed inset-0 z-[75] flex items-start justify-end p-3"
        >
          <div
            className="absolute inset-0 bg-black/25"
            aria-hidden="true"
            onClick={() => setBoardLayoutMenuOpen(false)}
          />
          <div className="relative mt-12 max-h-[min(70vh,28rem)] w-[min(17rem,calc(100vw-1.5rem))] overflow-y-auto overscroll-contain rounded-xl border border-[var(--stroke)] bg-[var(--cbg)] p-1.5 shadow-[0_9px_26px_var(--glass-shade)]">
            {options.map((option) => {
              const pressed = option.layout === effectiveLayout;
              return (
                <button
                  key={option.layout}
                  type="button"
                  data-testid={`board-layout-option-${option.layout}`}
                  aria-pressed={pressed}
                  disabled={!option.available}
                  onClick={() => {
                    chooseLayout(option.layout);
                    setBoardLayoutMenuOpen(false);
                  }}
                  className={`flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs ${
                    pressed
                      ? "border border-[var(--accent-edge)] bg-[var(--selected)] text-[var(--accent-label)]"
                      : "border border-transparent text-[var(--tx)] hover:bg-[var(--control-hover)]"
                  } disabled:bg-[var(--control-fill)] disabled:text-[var(--mut)]`}
                >
                  <span className="min-w-0 flex-1 truncate">{layoutLabel(option.layout)}</span>
                  {option.reason !== null && (
                    <span className="shrink-0 text-[10px] font-medium text-[var(--status-warn)]">
                      {i18n.t(LAYOUT_REASON_KEYS[option.reason])}
                    </span>
                  )}
                  {pressed && <Check size={13} aria-hidden="true" />}
                  <LayoutThumbnail layout={option.layout} board />
                </button>
              );
            })}
          </div>
        </div>
      )}
      {/* T07：设置页面层是工作区外壳的兄弟层——外壳整体 inert 但仍挂载，
          Board / SessionDetail 的草稿、滚动、筛选与预览目标不丢失。 */}
      {paired === true && settingsOpen && (
        <RemoteSettings hostId={hostIdentity} onBack={closeSettings} />
      )}
      {paired === true && hostIdentity !== null && historyOpen && (
        <ArchiveWorkspace
          tier={layoutState.tier}
          onExit={() => setHistoryOpen(false)}
          onUnpaired={handleUnpaired}
          hostId={hostIdentity}
        />
      )}
      {/* M5 P3-b：null（探测中）与 false（未配对）分診——探测期渲染连接指示器，
          不再出现密码表单（实测走隧道探测有一二十秒延迟，密码页先出像「时滞掉线」）。
          T2 2.1：pendingApproval 时渲染等待页（唯一轮询 /pair/status），批准后
          同一页面直接进看板；真吊销由 onPairingRevoked 清态回 PIN。 */}
      {paired !== true && (
        <PairPage
          onPaired={() => {
            setPendingApproval(false);
            onPaired();
          }}
          probing={paired === null}
          pending={pendingApproval}
          probeNetworkError={probeNetworkError}
          onPairingRevoked={revokePairing}
          onRestoredPaired={() => {
            pairStatusSeqRef.current += 1;
            setPendingApproval(false);
            pairedRef.current = true;
            setPaired(true);
          }}
          titleRef={pairTitleRef}
        />
      )}
      {/* T3 未信任预检的 toast 承载面：移动端入口此前零 sonner 挂载（toast 会落进
          虚空，UsageExportActions 同款顾虑）——App 根常驻一枚，路由切换不丢 */}
      <Toaster position="top-center" />
    </>
  );
}
