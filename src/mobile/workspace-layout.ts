// T06：工作区六种组合、自动档位与跨档接管的纯逻辑。
//
// 设计依据 docs/engineering/specs/2026-11-22-remote-web-workspace-ui-design.md
// §1.1（六种组合）、§1.2（自动档位与手选有效期）、§1.3（会话与阅读状态）。
// 本模块不依赖 React/DOM，App 外壳与测试共用同一份判定，避免阈值或接管规则分叉。
//
// 关键概念：
// - 甲（a）= 会话看板，乙（b）= 当前会话对话，丙（c）= 当前会话文件/子代理详情；
// - 档位（tier）由工作区容器可用 CSS 宽度与当前根字号下的实际栏位度量共同决定
//   （880 / 1200 仅作无实测度量时的工程兜底）；
// - 手选（manual）只在同一档位内有效；真正的外层宽度跨档由新档位默认组合接管，
//   界面倍率造成的临时空间不足只降有效显示，不改写手选；
// - 甲出现于多栏时，甲右缘分隔条用鼠标/触屏/键盘调整宽度，两侧各保最低可用
//   宽度（UI-2，2026-12-02）；「仅详情」（丙）承接独立阅读与返回。

/** 六种有效组合（顺序即布局控件的可读展示顺序） */
export type WorkspaceLayout = "a" | "b" | "c" | "ab" | "bc" | "abc";

/** 栏位代号 */
export type WorkspacePane = "a" | "b" | "c";

/** 宽度档位：1 = 单栏、2 = 双栏、3 = 三栏 */
export type WidthTier = 1 | 2 | 3;

export interface LayoutThresholds {
  /** 达到该宽度进入双栏档（含临界值） */
  twoPane: number;
  /** 达到该宽度进入三栏档（含临界值） */
  threePane: number;
}

/** 原型校准起点：发布阈值以实测可读性为准（spec §1.2 / §6） */
export const DEFAULT_LAYOUT_THRESHOLDS: LayoutThresholds = { twoPane: 880, threePane: 1200 };

/** 六个组合的固定展示顺序：单栏 → 双栏 → 三栏，与文案长度一致便于窄屏阅读 */
export const WORKSPACE_LAYOUTS: readonly WorkspaceLayout[] = ["a", "b", "c", "ab", "bc", "abc"];

/** 组合是否包含某栏 */
export function layoutIncludes(layout: WorkspaceLayout, pane: WorkspacePane): boolean {
  return layout.includes(pane);
}

// ===== UI-2：甲栏分隔条与各栏最低可用宽（2026-12-02）=====
// 最低宽/分隔条/上限都以**根字号 rem**为基准（标准 16px 时即下面常量标注的 px）。
// 界面大小（data-ui-scale）与系统大字都改实际根字号，因此百分比放大时分隔条与
// 内容栏最低宽一起增长——不再用固定 8px 去"抵消"百分比（T11：以甲乙丙各自最低
// 可用宽和实际分隔条共同限幅）。
/** 标准界面（根字号 16px）下甲栏起测宽度（spec §11.2：多栏时甲 320 CSS px 起测）= 20rem */
export const BOARD_PANE_MIN_WIDTH = 320;
/** 标准界面下乙/丙**各自**的最低可用宽度 = 27rem（432px）：
 *  - 双栏乙丙 432 + 内部分隔条 6 + 432 = 870 ≤ 双栏阈值 880；
 *  - 三栏 320 + 甲分隔条 6 + 432 + 内部分隔条 6 + 432 = 1196 ≤ 三栏阈值 1200。
 *  两栏同宽下限也让默认 50/50 的内部比例在阈值处同时满足各自最低宽。 */
export const CONTENT_PANE_MIN_WIDTH = 432;
/** 甲右缘分隔条占位（BoardSplitHandle 的 w-1.5 = 0.375rem；标准界面 6px，
 *  与乙丙内部分隔条一致，见 A3 样式统一） */
export const BOARD_SPLIT_HANDLE_WIDTH = 6;
/** 乙丙之间内部分隔条占位（SplitHandle 的 w-1.5 = 0.375rem；标准界面 6px） */
export const DETAIL_SPLIT_HANDLE_WIDTH = 6;
/** 甲栏拖动上限（35rem；标准界面 560px）——不许看板在多栏里独占整屏 */
export const BOARD_PANE_MAX_WIDTH = 560;
/** 甲栏拖动的键盘步长（1.5rem；标准界面 24px）：方向键一次，Shift 加速 4 倍 */
export const BOARD_PANE_KEY_STEP = 24;

/** 当前根字号下的实际栏位度量（CSS px）。根字号 = 浏览器/系统基准 × 界面百分比，
 *  所以这里的数值就是 rem 分隔条与最低宽在页面上的实际尺寸，不读 devicePixelRatio。 */
export interface WorkspacePaneMetrics {
  /** 实际根字号（CSS px） */
  rootFontPx: number;
  /** 甲栏最低宽 */
  boardPaneMin: number;
  /** 乙栏最低宽 */
  conversationPaneMin: number;
  /** 丙栏最低宽 */
  detailPaneMin: number;
  /** 甲右缘分隔条实际宽 */
  boardHandle: number;
  /** 乙丙内部分隔条实际宽 */
  detailHandle: number;
  /** 甲栏拖动上限 */
  boardPaneMax: number;
  /** 键盘步长 */
  keyStep: number;
}

const round2 = (value: number): number => Math.round(value * 100) / 100;

/** 按实际根字号换算栏位度量：0/非有限值按标准 16px 兜底（不猜更大的界面） */
export function workspacePaneMetrics(rootFontPx: number = 16): WorkspacePaneMetrics {
  const root = Number.isFinite(rootFontPx) && rootFontPx > 0 ? rootFontPx : 16;
  const scale = root / 16;
  return {
    rootFontPx: root,
    boardPaneMin: round2(BOARD_PANE_MIN_WIDTH * scale),
    conversationPaneMin: round2(CONTENT_PANE_MIN_WIDTH * scale),
    detailPaneMin: round2(CONTENT_PANE_MIN_WIDTH * scale),
    boardHandle: round2(BOARD_SPLIT_HANDLE_WIDTH * scale),
    detailHandle: round2(DETAIL_SPLIT_HANDLE_WIDTH * scale),
    boardPaneMax: round2(BOARD_PANE_MAX_WIDTH * scale),
    keyStep: round2(BOARD_PANE_KEY_STEP * scale),
  };
}

/** 组合在并排时的最低总宽：甲/乙/丙各自最低 + 实际分隔条（单栏组合不参与并排限幅）。
 *  三栏把乙、丙**分别**计入，而不是只给乙丙一个合计值。 */
export function layoutMinWidth(
  layout: WorkspaceLayout,
  metrics: WorkspacePaneMetrics = workspacePaneMetrics()
): number {
  switch (layout) {
    case "ab":
      return round2(metrics.boardPaneMin + metrics.boardHandle + metrics.conversationPaneMin);
    case "bc":
      return round2(metrics.conversationPaneMin + metrics.detailHandle + metrics.detailPaneMin);
    case "abc":
      return round2(
        metrics.boardPaneMin +
          metrics.boardHandle +
          metrics.conversationPaneMin +
          metrics.detailHandle +
          metrics.detailPaneMin
      );
    case "a":
      return metrics.boardPaneMin;
    case "b":
      return metrics.conversationPaneMin;
    case "c":
      return metrics.detailPaneMin;
  }
}

/** 该组合在当前容器里能否并排。单栏组合总能占满可用宽度（重排而非并排），恒 true；
 *  容器宽未知（0/非有限）视为放不下，由上层保守降档。 */
export function layoutFits(
  layout: WorkspaceLayout,
  containerWidth: number,
  metrics: WorkspacePaneMetrics = workspacePaneMetrics()
): boolean {
  if (layout.length === 1) return true;
  if (!Number.isFinite(containerWidth) || containerWidth <= 0) return false;
  return containerWidth >= layoutMinWidth(layout, metrics);
}

export interface BoardPaneRange {
  /** 当前容器下甲栏允许的最小宽度 */
  min: number;
  /** 当前容器下甲栏允许的最大宽度 */
  max: number;
  /** 容器连「甲最低宽 + 相邻各栏最低宽 + 实际分隔条」都放不下 → 不可并排（上层应降档） */
  draggable: boolean;
}

/**
 * 甲栏拖动限幅：按当前容器**实际 CSS 可用宽度**算出甲的 [min, max]。
 * - 空间不足 → `draggable:false`，上层必须按容器降档，**不假装甲=最低宽**；
 * - 空间足够 → max = 容器宽 − 相邻栏各自最低宽 − 实际分隔条，再夹拖拽上限。
 * 三栏时相邻栏 = 乙 + 内部分隔条 + 丙，乙、丙各保自己的最低可用宽（不是只保合计）。
 * 内部分隔条拖动不改外层档位。
 */
export function boardPaneWidthRange(
  containerWidth: number,
  tier: 2 | 3 = 2,
  metrics: WorkspacePaneMetrics = workspacePaneMetrics()
): BoardPaneRange {
  const boardMin = metrics.boardPaneMin;
  const siblingMin =
    tier === 3
      ? metrics.conversationPaneMin + metrics.detailHandle + metrics.detailPaneMin
      : metrics.conversationPaneMin;
  if (!Number.isFinite(containerWidth) || containerWidth <= 0) {
    return { min: boardMin, max: boardMin, draggable: false };
  }
  if (containerWidth < boardMin + siblingMin + metrics.boardHandle) {
    return { min: 0, max: 0, draggable: false };
  }
  const max = Math.min(metrics.boardPaneMax, containerWidth - siblingMin - metrics.boardHandle);
  return { min: boardMin, max: Math.max(boardMin, max), draggable: true };
}

/** 把期望甲宽限制到当前容器允许的范围（拖动/键盘/窗口变化共用） */
export function clampBoardPaneWidth(
  desiredWidth: number,
  containerWidth: number,
  tier: 2 | 3 = 2,
  metrics: WorkspacePaneMetrics = workspacePaneMetrics()
): number {
  const range = boardPaneWidthRange(containerWidth, tier, metrics);
  if (!range.draggable) return 0;
  if (!Number.isFinite(desiredWidth)) return range.min;
  return Math.min(range.max, Math.max(range.min, desiredWidth));
}

/** 未手调时扣除全部分隔条后尽量均分；最小宽与甲栏既有限幅优先。 */
export function defaultBoardPaneWidth(
  layout: "ab" | "abc",
  containerWidth: number,
  metrics: WorkspacePaneMetrics = workspacePaneMetrics()
): number {
  const handles = metrics.boardHandle + (layout === "abc" ? metrics.detailHandle : 0);
  const ideal = (containerWidth - handles) / layout.length;
  return clampBoardPaneWidth(ideal, containerWidth, layout === "abc" ? 3 : 2, metrics);
}

/**
 * 按容器实际可用宽度做**呈现**降档（不写回手选状态）：
 * 甲乙丙 → 乙丙 → 乙；甲乙 → 乙；乙丙放不下 → 乙。容器恢复后手选组合自动回来。
 * 与「档位」解耦：界面百分比/系统大字让各栏最低宽增长时，即使宽度仍在三栏档，
 * 空间不够也逐级降档（不能靠固定档位与固定 8px 抵消百分比）。
 */
export function downgradeLayoutForSpace(
  layout: WorkspaceLayout,
  containerWidth: number,
  metrics: WorkspacePaneMetrics = workspacePaneMetrics()
): WorkspaceLayout {
  if (layout === "ab") return layoutFits("ab", containerWidth, metrics) ? "ab" : "b";
  if (layout === "bc") return layoutFits("bc", containerWidth, metrics) ? "bc" : "b";
  if (layout === "abc") {
    if (layoutFits("abc", containerWidth, metrics)) return "abc";
    if (layoutFits("bc", containerWidth, metrics)) return "bc";
    return "b";
  }
  return layout;
}

/**
 * 甲栏空间不足时的呈现降档（旧布尔入口，保留兼容）：
 * 甲乙 → 乙、甲乙丙 → 乙丙；其余布局原样。
 */
export function layoutWithoutBoardWhenCramped(
  layout: WorkspaceLayout,
  draggable: boolean
): WorkspaceLayout {
  if (draggable) return layout;
  if (layout === "ab") return "b";
  if (layout === "abc") return "bc";
  return layout;
}

/**
 * 可用宽度 → 自动档位（临界值归入更高档）。
 *
 * 有当前栏位度量时按实际最小宽判定：三栏档必须放得下甲乙丙；自动双栏档必须
 * 放得下阅读详情时的乙丙。甲乙的最小宽更小，它单独放得下只影响入场目标检查与
 * 菜单手选可用性，不另设一个自动双栏门槛。没有度量时保留 880 / 1200 工程兜底。
 */
export function resolveWidthTier(
  width: number,
  thresholds: LayoutThresholds = DEFAULT_LAYOUT_THRESHOLDS,
  metrics?: WorkspacePaneMetrics
): WidthTier {
  if (metrics !== undefined) {
    if (layoutFits("abc", width, metrics)) return 3;
    if (layoutFits("bc", width, metrics)) return 2;
    return 1;
  }
  if (width >= thresholds.threePane) return 3;
  if (width >= thresholds.twoPane) return 2;
  return 1;
}

/**
 * 从独立看板进入会话：两栏档必须是甲乙；与外层跨档的阅读优先规则分开。
 * fit 用于复核当前目标组合，避免档位快照与最新界面倍率之间出现竞态时强行并排。
 */
export function resolveEntryLayout(tier: WidthTier, fit?: LayoutFitInput): WorkspaceLayout {
  const requested = tier === 3 ? "abc" : tier === 2 ? "ab" : "b";
  if (fit === undefined || layoutFits(requested, fit.containerWidth, fit.metrics)) {
    return requested;
  }
  // 三栏目标临时放不下时仍走「入场」优先级，不误用跨档的乙丙。
  return requested === "abc" ? resolveEntryLayout(2, fit) : "b";
}

/** 外层宽度跨档：未选会话永远甲；已选会话按乙 / 乙丙 / 甲乙丙阅读优先。 */
export function resolveAutoLayout(tier: WidthTier, hasSelection: boolean): WorkspaceLayout {
  if (!hasSelection) return "a";
  if (tier === 3) return "abc";
  if (tier === 2) return "bc";
  return "b";
}

/** 布局控件里某项不可用的原因（文案由调用方按 i18n 输出） */
export type LayoutUnavailableReason = "needs-session" | "needs-two-pane" | "needs-three-pane";

export interface LayoutOption {
  layout: WorkspaceLayout;
  available: boolean;
  /** available=true 时为 null；否则给出可见原因 */
  reason: LayoutUnavailableReason | null;
}

/**
 * 当前档位与实测空间下六个组合的可用性。
 * 「需先选会话」优先于「空间不足」：未选会话时空间再宽也不能进入乙/丙。
 * 传 fit（当前容器实测宽 + 栏位度量）时，手选可用性直接由每个组合自己的最小宽
 * 决定，不再被自动档位二次拒绝。因此甲乙单独放得下时，即使自动档仍是一档（乙丙
 * 放不下），用户也可手选甲乙；三栏同理。未传 fit 时保留原纯档位语义。
 */
export interface LayoutFitInput {
  containerWidth: number;
  metrics?: WorkspacePaneMetrics;
}

export function layoutOptions(
  tier: WidthTier,
  hasSelection: boolean,
  fit?: LayoutFitInput
): LayoutOption[] {
  return WORKSPACE_LAYOUTS.map((layout) => {
    if (layout === "a") return { layout, available: true, reason: null };
    if (!hasSelection) {
      return { layout, available: false, reason: "needs-session" };
    }
    const paneCount = layout.length;
    if (fit !== undefined && paneCount >= 2) {
      if (!layoutFits(layout, fit.containerWidth, fit.metrics ?? workspacePaneMetrics())) {
        return {
          layout,
          available: false,
          reason: paneCount === 3 ? "needs-three-pane" : "needs-two-pane",
        };
      }
      return { layout, available: true, reason: null };
    }
    if (paneCount === 2 && tier < 2) {
      return { layout, available: false, reason: "needs-two-pane" };
    }
    if (paneCount === 3 && tier < 3) {
      return { layout, available: false, reason: "needs-three-pane" };
    }
    return { layout, available: true, reason: null };
  });
}

export interface ResizeLayoutState {
  layout: WorkspaceLayout;
  tier: WidthTier;
  /** 用户是否在同一档位内手选过布局 */
  manual: boolean;
}

export interface ResizedLayout {
  layout: WorkspaceLayout;
  manual: boolean;
}

/**
 * 工作区宽度跨档后的布局判定。
 * - 未选会话 → 甲；
 * - 全屏阅读中（readingFullscreen）→ 丙（跨档保持阅读）；
 * - 同档 → 保留当前手选组合与 manual 标记；
 * - 已选会话后跨档 → 新档位阅读优先组合，manual 清空（手选甲也不例外）。
 *
 * 全屏退出可复用本函数：以「进入全屏前记录的 {layout, tier, manual}」为 previous、
 * 当前档位为 nextTier、readingFullscreen=false 调用——同档即恢复进入前组合，跨档即
 * 走当前档默认（见 spec §1.2）。
 */
export function resolveResizeLayout(
  previous: ResizeLayoutState,
  nextTier: WidthTier,
  hasSelection: boolean,
  readingFullscreen: boolean
): ResizedLayout {
  if (!hasSelection) return { layout: "a", manual: false };
  if (readingFullscreen) return { layout: "c", manual: false };
  if (nextTier === previous.tier) {
    return { layout: previous.layout, manual: previous.manual };
  }
  return { layout: resolveAutoLayout(nextTier, true), manual: false };
}

/**
 * 打开详情（文件/子代理/文件面板）时确保丙可见：
 * - 已含丙 → 原样；
 * - 单栏档 → 丙（乙被替换，返回乙由移动返回路径处理）；
 * - 双栏档：甲乙 → 乙丙（加丙优先保乙，甲是列表而非当前会话）；
 * - 三栏档：甲乙 → 甲乙丙，其余 → 乙丙。
 */
export function layoutWithDetail(layout: WorkspaceLayout, tier: WidthTier): WorkspaceLayout {
  if (layoutIncludes(layout, "c")) return layout;
  if (tier === 1) return "c";
  if (layout === "ab" && tier === 3) return "abc";
  return "bc";
}

/**
 * 等待批准/答题提示的「进入对话」入口：确保乙可见。
 * - 已含乙 → 原样；
 * - 甲：单栏档 → 乙，双栏/三栏档 → 甲乙（保留看板上下文）；
 * - 丙：单栏档 → 乙（移动返回路径），双栏/三栏档 → 乙丙（保留详情阅读）。
 */
export function layoutWithConversation(layout: WorkspaceLayout, tier: WidthTier): WorkspaceLayout {
  if (layoutIncludes(layout, "b")) return layout;
  if (layout === "a") return tier === 1 ? "b" : "ab";
  return tier === 1 ? "b" : "bc";
}

/** 收起详情栏：甲乙丙 → 甲乙；乙丙/丙 → 乙；不含丙的组合原样返回 */
export function layoutWithoutDetail(layout: WorkspaceLayout): WorkspaceLayout {
  if (!layoutIncludes(layout, "c")) return layout;
  if (layout === "abc") return "ab";
  return "b";
}
