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
import { ArrowLeft, Check, ChevronDown, MessageSquare, PanelLeft, Settings } from "lucide-react";
import { ArchiveWorkspace } from "./ArchiveBoard";
import Board from "./Board";
import { sessionIdentityKey } from "./board-logic";
import PairPage from "./PairPage";
import RemoteSettings from "./RemoteSettings";
import SessionDetail, { type SessionDetailPresentation } from "./SessionDetail";
import {
  EMPTY_WORKSPACE_STATE,
  createWorkspaceStore,
  workspaceKey,
  type WorkspacePatch,
  type WorkspaceStore,
} from "./workspace-state";
import {
  REMOTE_PREFERENCES_PENDING_SCOPE,
  remotePreferencesHostScope,
  setRemotePreferencesScope,
} from "./remote-preferences";
import { applyRemoteTheme } from "./theme";
import { advancePairingEpoch, isPairingEpochCurrent } from "./pairing-epoch";
import {
  layoutIncludes,
  layoutOptions,
  layoutWithConversation,
  layoutWithDetail,
  layoutWithoutDetail,
  resolveAutoLayout,
  resolveResizeLayout,
  resolveWidthTier,
  type LayoutUnavailableReason,
  type ResizeLayoutState,
  type WidthTier,
  type WorkspaceLayout,
} from "./workspace-layout";
import i18n from "@/i18n";
import type { Session } from "@/types/session";

/** Session 字段全为原始值（string|number|boolean|null）→ 逐字段浅比较即全等。
 *  T1 活状态流：用于「活会话与本轮数据无变化时复用旧引用」，避免每拍数据都换
 *  selected 对象身份引起详情页无谓重渲染 */
function shallowEqualSession(a: Session, b: Session): boolean {
  const keys = Object.keys(a) as (keyof Session)[];
  if (keys.length !== Object.keys(b).length) return false;
  return keys.every((k) => a[k] === b[k]);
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

/** 工作区布局状态机（T06）：档位、当前组合、手选标记、乙丙上下与全屏阅读。
 *  fullscreenReturn 记录进入全屏前的布局/档位/手选标记，退出时按「原档恢复、跨档取
 *  当前默认」还原（spec §1.2）。 */
interface WorkspaceLayoutState {
  tier: WidthTier;
  layout: WorkspaceLayout;
  manual: boolean;
  /** 乙丙上下是乙丙组合的呈现参数（不单独成为一种组合） */
  bcStacked: boolean;
  fullscreen: boolean;
  fullscreenReturn: ResizeLayoutState | null;
}

function initialTier(): WidthTier {
  if (typeof window === "undefined") return 1;
  return resolveWidthTier(window.innerWidth);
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
  // T1 活状态流：进入详情时定格的快照经 handleSessionsChanged 按 (agentType,id)
  // 对齐到 Board 既有轮询数据（SSE 跃迁/快照 + 降级 3s 轮询）——停留详情期间
  // status 自动更新（红卡/总结横幅自动切换），无需重进页面
  const [selected, setSelected] = useState<Session | null>(null);
  // 历史会话区（spec §10.1）：historyOpen = 历史工作区开关。列表/详情选择由
  // ArchiveWorkspace 自持（宽屏并排、窄屏列表→详情→返回），查看与恢复都不离开历史区
  const [historyOpen, setHistoryOpen] = useState(false);
  // ===== T06：工作区布局状态 =====
  const [layoutState, setLayoutState] = useState<WorkspaceLayoutState>(() => ({
    tier: initialTier(),
    layout: "a",
    manual: false,
    bcStacked: false,
    fullscreen: false,
    fullscreenReturn: null,
  }));
  const [layoutMenuOpen, setLayoutMenuOpen] = useState(false);
  /** T07：远程设置是工作区内的独立页面层（覆盖层，不卸载 Board / SessionDetail） */
  const [settingsOpen, setSettingsOpen] = useState(false);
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
  const workspaceStoreRef = useRef<WorkspaceStore | null>(null);
  if (workspaceStoreRef.current === null) {
    workspaceStoreRef.current = createWorkspaceStore();
  }
  const workspaceStore = workspaceStoreRef.current;
  const workspaceScope = `${workspaceOrigin}|${hostIdentity ?? "unconfirmed"}`;
  const activeWorkspaceKey = selected === null ? null : workspaceKey(workspaceScope, selected);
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

  // ===== T06：容器宽度 → 自动档位 =====
  // 量**实际工作区内容宽度**：ResizeObserver 直接消费 entry.contentRect.width，
  // window.resize 回退 documentElement.clientWidth（不含滚动条），无布局环境再回退
  // innerWidth。跨档才重算布局：同档缩放保留手选，跨档由新档默认接管（全屏保持丙）。
  const readWorkspaceWidth = useCallback((): number => {
    const el = workspaceGridRef.current;
    if (el !== null && el.clientWidth > 0) return el.clientWidth;
    if (typeof document !== "undefined") {
      const viewportWidth = document.documentElement.clientWidth;
      if (viewportWidth > 0) return viewportWidth;
    }
    return typeof window === "undefined" ? 0 : window.innerWidth;
  }, []);

  /** 应用一次实测宽度。0 / 非有限值（隐藏容器、旧内核）不参与判定，避免把 0
   *  误读成单栏档导致布局抖动。 */
  const applyWorkspaceWidth = useCallback((width: number) => {
    if (!Number.isFinite(width) || width <= 0) return;
    const next = resolveWidthTier(width);
    setLayoutState((prev) => {
      if (prev.tier === next) return prev;
      const resolved = resolveResizeLayout(
        { layout: prev.layout, tier: prev.tier, manual: prev.manual },
        next,
        selectedRef.current !== null,
        prev.fullscreen
      );
      // 跨档自动接管时「乙丙上下」回到外侧默认（上下是乙丙的呈现参数，不跨档继承）；
      // 同档缩放 / 手选甲 / 全屏阅读保持参数，退出全屏时再按档位决定是否恢复。
      // 自动档进入乙丙时同样不继承上下参数（manual=false 的组合没有上下含义）。
      const takeover = !prev.fullscreen && prev.layout !== "a";
      const autoBc = resolved.layout === "bc" && !resolved.manual;
      return {
        ...prev,
        tier: next,
        layout: resolved.layout,
        manual: resolved.manual,
        bcStacked: takeover || autoBc ? false : prev.bcStacked,
      };
    });
  }, []);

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
  const openSettings = useCallback(() => {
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
      settingsTriggerRef.current?.focus();
    }
  }, [settingsOpen]);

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

  // 菜单打开时把焦点放到当前组合（键盘/读屏用户不必从头 Tab）
  useEffect(() => {
    if (!layoutMenuOpen) return;
    const currentId =
      layoutState.layout === "bc" && layoutState.manual && layoutState.bcStacked
        ? "layout-option-stacked"
        : `layout-option-${layoutState.layout}`;
    layoutMenuRef.current?.querySelector<HTMLElement>(`[data-testid="${currentId}"]`)?.focus();
  }, [layoutMenuOpen, layoutState.layout, layoutState.manual, layoutState.bcStacked]);

  // ===== T06：布局状态机动作 =====
  const hasSelection = selected !== null;
  /** 乙丙上下只在「同档 + 用户手选乙丙」时有效：自动档进入乙丙一律回到外侧并排 */
  const stackedActive = layoutState.layout === "bc" && layoutState.manual && layoutState.bcStacked;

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
      setLayoutState((prev) => ({
        ...prev,
        layout,
        manual: true,
        // 乙丙上下只是乙丙的呈现参数：只有「乙丙上下」动作保留 true；用户改选
        // 任何其他组合即结束该手选，之后回到乙丙按外侧并排。
        bcStacked: false,
        fullscreen: false,
        fullscreenReturn: null,
      }));
      closeLayoutMenu(true);
    },
    [closeLayoutMenu]
  );

  /** 乙丙上下（选中即进入乙丙组合的上下排布） */
  const chooseStacked = useCallback(() => {
    const available = layoutOptions(layoutState.tier, hasSelection).some(
      (option) => option.layout === "bc" && option.available
    );
    if (!available) return;
    setLayoutState((prev) => ({
      ...prev,
      layout: "bc",
      manual: true,
      bcStacked: true,
      fullscreen: false,
      fullscreenReturn: null,
    }));
    closeLayoutMenu(true);
  }, [closeLayoutMenu, hasSelection, layoutState.tier]);

  /** 进入/退出全屏阅读：进入时记录原布局，退出按「原档恢复 / 跨档取默认」 */
  const toggleFullscreen = useCallback(() => {
    if (layoutMenuOpen) closeLayoutMenu(true);
    setLayoutState((prev) => {
      if (prev.fullscreen) {
        const returned = prev.fullscreenReturn;
        const resolved =
          returned !== null
            ? resolveResizeLayout(returned, prev.tier, true, false)
            : { layout: resolveAutoLayout(prev.tier, true), manual: false };
        // 原档恢复保留进入前的上下参数；跨档采用新档默认（外侧并排）
        const restoreSameTier = returned !== null && returned.tier === prev.tier;
        return {
          ...prev,
          layout: resolved.layout,
          manual: resolved.manual,
          bcStacked: restoreSameTier ? prev.bcStacked : false,
          fullscreen: false,
          fullscreenReturn: null,
        };
      }
      if (selectedRef.current === null || !layoutIncludes(prev.layout, "c")) return prev;
      return {
        ...prev,
        fullscreen: true,
        fullscreenReturn: { layout: prev.layout, tier: prev.tier, manual: prev.manual },
        // 全屏阅读语义 = 只看丙；退出时再恢复进入前组合
        layout: "c",
        manual: false,
      };
    });
  }, [closeLayoutMenu, layoutMenuOpen]);

  /** 乙隐藏时的待处理提示入口：确保对话（乙）可见 */
  const showConversation = useCallback(() => {
    setLayoutState((prev) => ({
      ...prev,
      layout: layoutWithConversation(prev.layout, prev.tier),
      manual: true,
      fullscreen: false,
      fullscreenReturn: null,
    }));
  }, []);

  /** SessionDetail 请求显示丙（点文件链接/子代理/文件面板） */
  const requestDetail = useCallback(() => {
    setLayoutState((prev) => {
      if (selectedRef.current === null) return prev;
      const next = layoutWithDetail(prev.layout, prev.tier);
      if (next === prev.layout) return prev;
      return { ...prev, layout: next, manual: true, fullscreen: false, fullscreenReturn: null };
    });
  }, []);

  /** SessionDetail 主动收起丙（关预览/文件面板）：abc→ab，bc/c→b */
  const hideDetail = useCallback(() => {
    setLayoutState((prev) => {
      const next = layoutWithoutDetail(prev.layout);
      if (next === prev.layout) return prev;
      return { ...prev, layout: next, manual: true, fullscreen: false, fullscreenReturn: null };
    });
  }, []);

  /** 选中会话：从首页/手选甲进入 → 按当前档位给默认组合；工作区内换会话保留手选。
   *  F05：主机身份未确认前不得打开会话——工作区状态与偏好都还没有可归属的
   *  「已核实主机」scope，先保守停在看板（等 /host 载荷到达）。 */
  const handleOpenSession = useCallback((session: Session) => {
    if (hostIdentityRef.current === null) {
      // 主机身份未确认：不打开、不发详情请求；给出可见原因（不静默死点）
      toast.error(i18n.t("mobile.workspace.hostIdentityPending"));
      return;
    }
    setSelected(session);
    setConversationAttention(false);
    setLayoutState((prev) => {
      if (prev.layout !== "a") return prev;
      return {
        ...prev,
        layout: resolveAutoLayout(prev.tier, true),
        manual: false,
        // 自动档进入乙丙不继承上一会话手选的「上下」
        bcStacked: false,
        fullscreen: false,
        fullscreenReturn: null,
      };
    });
  }, []);

  // ===== F05：配对失效 / 主机身份切换时的上下文作废 =====
  /** 作废当前主机的全部工作区上下文：清选中（回看板/配对页）、关闭设置/历史/
   *  布局菜单（新建面板在 Board 内，随外壳卸载一并消失）、布局回甲，并把
   *  workspace store 换成全新实例——旧 SessionDetail 卸载后在途回执的闭包只
   *  持有旧 store，迟到写入碰不到下一台主机。 */
  const resetWorkspaceForNewHost = useCallback(() => {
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
      bcStacked: false,
      fullscreen: false,
      fullscreenReturn: null,
    }));
    workspaceStoreRef.current = createWorkspaceStore();
  }, []);

  // onPaired 双通道复用（PairPage 手动配对成功 / Board 首拍探测成功）：
  // Board 侧一次挂载只发一次，重复置 true 时 React 对相同值自动 bail out，无谓重渲染可忽略
  const onPaired = useCallback(() => {
    // F05 修复轮 3：只有从「非配对 / 新配对」进入才开新代际；同一配对内的重复
    // onPaired（Board 重渲染/幂等回调）不得打断在途归档/SSE 收尾。
    if (pairedRef.current !== true) advancePairingEpoch();
    pairedRef.current = true;
    setPaired(true);
  }, []);
  /** 配对失效（403）：除了回配对页，还必须立即失效旧主机的全部操作上下文。
   *  远程偏好切到中性 pending scope（不读 origin/A 槽位），并应用该 scope 的主题；
   *  主机身份清空 → 重新配对后即使 /host 迟来也不会恢复 A 的选中或草稿。
   *  `epoch`：调用方发起 403 判定时捕获的配对代际；迟到回调（B 已配对）直接忽略。
   *  **必须显式传入**——App 绝不在回调内现取当前 epoch（那会让旧 403 冒充新配对）。 */
  const handleUnpaired = useCallback(
    (epoch: number) => {
      if (!isPairingEpochCurrent(epoch)) return;
      advancePairingEpoch();
      pairedRef.current = false;
      setPaired(false);
      resetWorkspaceForNewHost();
      hostIdentityRef.current = null;
      setHostIdentity(null);
      setRemotePreferencesScope(REMOTE_PREFERENCES_PENDING_SCOPE);
      applyRemoteTheme();
    },
    [resetWorkspaceForNewHost]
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
  // Board 每拍数据上报（回调引用稳定）：按会话身份找回活会话替换 selected。
  // 找不到（会话已下卡 / 过滤掉）→ 保留原快照（详情页不闪空）；
  // 字段全等 → 复用旧引用（React bail out，零重渲染）
  const handleSessionsChanged = useCallback((sessions: Session[]) => {
    setSelected((prev) => {
      if (prev === null) return prev;
      const live = sessions.find((s) => s.agentType === prev.agentType && s.id === prev.id);
      if (live === undefined || shallowEqualSession(live, prev)) return prev;
      return live;
    });
  }, []);
  // 返回看板：清空选中、布局回甲；Board 全程常驻挂载（仅 hidden 切换），
  // 会话数据与滚动位置原生保留（对齐 paired!=='false' 的既有 hidden 模式）
  const onBackToBoard = useCallback(() => {
    setSelected(null);
    setConversationAttention(false);
    setLayoutState((prev) => ({
      ...prev,
      layout: "a",
      manual: false,
      bcStacked: false,
      fullscreen: false,
      fullscreenReturn: null,
    }));
  }, []);
  /** 工作区返回（统一返回路径）：全屏 → 退出全屏；丙 → 乙；其余 → 看板（甲）。
   *  手机因此保留 丙 → 乙 → 甲 的逐级返回，桌面/首页仍是一步回看板。 */
  const handleWorkspaceBack = useCallback(() => {
    closeLayoutMenu(false);
    if (layoutState.fullscreen) {
      toggleFullscreen();
      return;
    }
    if (layoutState.layout === "c") {
      setLayoutState((prev) => ({ ...prev, layout: "b", manual: true }));
      return;
    }
    onBackToBoard();
  }, [
    closeLayoutMenu,
    layoutState.fullscreen,
    layoutState.layout,
    onBackToBoard,
    toggleFullscreen,
  ]);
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

  // ===== T06：传给 SessionDetail 的呈现参数（单一实例，布局切换只改呈现） =====
  const presentation = useMemo<SessionDetailPresentation | undefined>(() => {
    if (!hasSelection) return undefined;
    return {
      conversation: layoutIncludes(layoutState.layout, "b"),
      detail: layoutIncludes(layoutState.layout, "c"),
      arrangement: stackedActive ? "stacked" : "side",
      fullscreen: layoutState.fullscreen,
    };
  }, [hasSelection, layoutState.layout, layoutState.fullscreen, stackedActive]);

  const currentLayoutLabel =
    layoutLabel(layoutState.layout) +
    (stackedActive ? i18n.t("mobile.workspace.stackedSuffix") : "");

  const backLabel = layoutState.fullscreen
    ? i18n.t("mobile.workspace.exitFullscreen")
    : layoutState.layout === "c"
      ? i18n.t("mobile.workspace.backToConversation")
      : i18n.t("mobile.detail.backToBoard");

  const bHidden = hasSelection && !layoutIncludes(layoutState.layout, "b");
  // 乙隐藏时的注意力：等待批准/答题，或对话发送区上报的阻断/失败/结果未知。
  // 注意入口本身无条件存在（顶栏 chat 钮）；这里只决定是否强调 + 横幅说明。
  const attentionActive =
    bHidden && selected !== null && (selected.status === "waiting" || conversationAttention);
  const attentionReason =
    selected !== null && selected.status === "waiting" ? "waiting" : "composer";

  const options = layoutOptions(layoutState.tier, hasSelection);
  const stackedAvailable = hasSelection && layoutState.tier >= 2;
  const fullscreenAvailable = hasSelection && layoutIncludes(layoutState.layout, "c");

  return (
    <>
      {/* 工作区外壳（T06）：顶栏 + 六栏网格。Board 与 SessionDetail 都常驻挂载，
          布局切换只改 hidden/宽度——T05 的草稿、滚动锚点与预览目标不随栏位切换销毁。
          未配对（paired=false）时不渲染；探测中（null）仍隐藏挂载 Board 完成首拍探测。 */}
      {paired !== false && (
        <div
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
          <header
            data-testid="workspace-bar"
            className="workspace-bar frosted-bar relative z-[60] flex shrink-0 items-center gap-2 px-3"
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
                {selected.title
                  ? `${selected.projectName} · ${selected.title}`
                  : selected.projectName}
              </span>
            ) : (
              <span className="min-w-0 flex-1" />
            )}
            {hasSelection && selected !== null && (
              <span
                data-testid="workspace-status-dot"
                aria-hidden="true"
                className={`inline-block h-2 w-2 shrink-0 rounded-full ${
                  selected.status === "waiting"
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
            {/* 统一布局控件：六种可读组合 + 乙丙上下 + 全屏阅读。任一单栏都从同一
                入口恢复其他栏；不可用项带可见原因。窄屏顶栏只留标题与控件，仍可达。 */}
            <div ref={layoutMenuRef} className="relative shrink-0">
              <button
                ref={layoutTriggerRef}
                type="button"
                data-testid="layout-control"
                aria-haspopup="dialog"
                aria-expanded={layoutMenuOpen}
                aria-label={i18n.t("mobile.workspace.layoutAria")}
                onClick={() => setLayoutMenuOpen((open) => !open)}
                className="ui-button"
              >
                <PanelLeft size={14} aria-hidden="true" />
                <span className="max-w-[7.5rem] truncate">{currentLayoutLabel}</span>
                <ChevronDown size={12} aria-hidden="true" />
              </button>
              {layoutMenuOpen && (
                <div
                  data-testid="layout-menu"
                  role="dialog"
                  aria-modal="false"
                  aria-label={i18n.t("mobile.workspace.layoutAria")}
                  className="absolute top-full right-0 z-50 mt-1 max-h-[min(70vh,28rem)] w-[min(17rem,calc(100vw-1.5rem))] overflow-y-auto overscroll-contain rounded-xl border border-[var(--stroke)] bg-[var(--cbg)] p-1.5 shadow-[0_9px_26px_var(--glass-shade)]"
                >
                  {options.map((option) => {
                    const pressed =
                      option.layout === layoutState.layout &&
                      !(option.layout === "bc" && stackedActive);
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
                      </button>
                    );
                  })}
                  <div className="my-1 border-t border-[var(--cb)]" />
                  <button
                    type="button"
                    data-testid="layout-option-stacked"
                    aria-pressed={stackedActive}
                    disabled={!stackedAvailable}
                    onClick={chooseStacked}
                    className={`flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs ${
                      stackedActive
                        ? "border border-[var(--accent-edge)] bg-[var(--selected)] text-[var(--accent-label)]"
                        : "border border-transparent text-[var(--tx)] hover:bg-[var(--control-hover)]"
                    } disabled:bg-[var(--control-fill)] disabled:text-[var(--mut)]`}
                  >
                    <span className="min-w-0 flex-1 truncate">
                      {i18n.t("mobile.workspace.layoutStacked")}
                    </span>
                    {!stackedAvailable && (
                      <span
                        data-testid="layout-reason-stacked"
                        className="shrink-0 text-[10px] font-medium text-[var(--status-warn)]"
                      >
                        {i18n.t(
                          hasSelection
                            ? "mobile.workspace.reasonNeedsTwoPane"
                            : "mobile.workspace.reasonNeedsSession"
                        )}
                      </span>
                    )}
                    {stackedActive && <Check size={13} aria-hidden="true" />}
                  </button>
                  <button
                    type="button"
                    data-testid="layout-option-fullscreen"
                    aria-pressed={layoutState.fullscreen}
                    disabled={!fullscreenAvailable}
                    onClick={toggleFullscreen}
                    className={`flex w-full items-center gap-2 rounded-lg px-2.5 py-1.5 text-left text-xs ${
                      layoutState.fullscreen
                        ? "border border-[var(--accent-edge)] bg-[var(--selected)] text-[var(--accent-label)]"
                        : "border border-transparent text-[var(--tx)] hover:bg-[var(--control-hover)]"
                    } disabled:bg-[var(--control-fill)] disabled:text-[var(--mut)]`}
                  >
                    <span className="min-w-0 flex-1 truncate">
                      {i18n.t(
                        layoutState.fullscreen
                          ? "mobile.workspace.exitFullscreen"
                          : "mobile.workspace.layoutFullscreen"
                      )}
                    </span>
                    {!fullscreenAvailable && (
                      <span
                        data-testid="layout-reason-fullscreen"
                        className="shrink-0 text-[10px] font-medium text-[var(--status-warn)]"
                      >
                        {i18n.t(
                          hasSelection
                            ? "mobile.workspace.reasonNeedsDetail"
                            : "mobile.workspace.reasonNeedsSession"
                        )}
                      </span>
                    )}
                    {layoutState.fullscreen && <Check size={13} aria-hidden="true" />}
                  </button>
                </div>
              )}
            </div>
            {/* T07：独立远程设置入口（工作区顶栏常驻，页面层可返回同一工作区） */}
            <button
              ref={settingsTriggerRef}
              type="button"
              data-testid="settings-open"
              aria-label={i18n.t("mobile.remoteSettings.openAria")}
              title={i18n.t("mobile.remoteSettings.openAria")}
              onClick={openSettings}
              className="ui-button shrink-0"
            >
              <Settings size={14} aria-hidden="true" />
              <span className="hidden sm:inline">{i18n.t("mobile.remoteSettings.open")}</span>
            </button>
          </header>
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
            data-layout={layoutState.layout}
            data-tier={layoutState.tier}
            data-bc-stacked={stackedActive ? "true" : "false"}
            className="workspace-grid"
          >
            {/* 甲：看板（常驻挂载，hidden 只切换可见性） */}
            <div
              data-testid="workspace-pane-a"
              hidden={!layoutIncludes(layoutState.layout, "a")}
              className="workspace-pane workspace-pane-board min-h-0 min-w-0"
            >
              <BoardView
                onPaired={onPaired}
                onUnpaired={handleUnpaired}
                onHostIdentity={handleHostIdentity}
                onOpenSession={handleOpenSession}
                selectedSessionKey={selected === null ? null : sessionIdentityKey(selected)}
                onOpenHistory={onOpenHistory}
                onSessionsChanged={handleSessionsChanged}
                createRequestActive={createRequestActive}
                onCreateRequestActiveChange={setCreateRequestActive}
              />
            </div>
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
                  onBack={handleWorkspaceBack}
                  workspaceKey={activeWorkspaceKey}
                  workspace={workspaceSnapshot}
                  onWorkspaceChange={updateWorkspace}
                  onDraftChange={setWorkspaceDraft}
                  onClearSubmittedDraft={clearSubmittedWorkspaceDraft}
                  presentation={presentation}
                  onRequestDetail={requestDetail}
                  onRequestConversation={showConversation}
                  onConversationAttentionChange={setConversationAttention}
                  onHideDetail={hideDetail}
                  onExitFullscreen={toggleFullscreen}
                />
              </div>
            )}
          </div>
        </div>
      )}
      {/* T07：设置页面层是工作区外壳的兄弟层——外壳整体 inert 但仍挂载，
          Board / SessionDetail 的草稿、滚动、筛选与预览目标不丢失。 */}
      {paired === true && settingsOpen && <RemoteSettings onBack={closeSettings} />}
      {paired === true && hostIdentity !== null && historyOpen && (
        <ArchiveWorkspace
          tier={layoutState.tier}
          onExit={() => setHistoryOpen(false)}
          onUnpaired={handleUnpaired}
          hostId={hostIdentity}
        />
      )}
      {/* M5 P3-b：null（探测中）与 false（未配对）分診——探测期渲染连接指示器，
          不再出现密码表单（实测走隧道探测有一二十秒延迟，密码页先出像「时滞掉线」） */}
      {paired !== true && <PairPage onPaired={onPaired} probing={paired === null} />}
      {/* T3 未信任预检的 toast 承载面：移动端入口此前零 sonner 挂载（toast 会落进
          虚空，UsageExportActions 同款顾虑）——App 根常驻一枚，路由切换不丢 */}
      <Toaster position="top-center" />
    </>
  );
}
