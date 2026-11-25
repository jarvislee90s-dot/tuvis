// T06：工作区六种组合、自动档位与跨档接管的纯逻辑。
//
// 设计依据 docs/engineering/specs/2026-11-22-remote-web-workspace-ui-design.md
// §1.1（六种组合）、§1.2（自动档位与手选有效期）、§1.3（会话与阅读状态）。
// 本模块不依赖 React/DOM，App 外壳与测试共用同一份判定，避免阈值或接管规则分叉。
//
// 关键概念：
// - 甲（a）= 会话看板，乙（b）= 当前会话对话，丙（c）= 当前会话文件/子代理详情；
// - 档位（tier）由工作区容器可用 CSS 宽度决定（880 / 1200 为原型校准起点）；
// - 手选（manual）只在同一档位内有效；跨档由新档位的默认组合接管；
// - 全屏阅读是例外：跨档保持丙，退出时按「原档恢复进入前组合 / 跨档取当前默认」。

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

/** 可用宽度 → 自动档位（临界值归入更高档） */
export function resolveWidthTier(
  width: number,
  thresholds: LayoutThresholds = DEFAULT_LAYOUT_THRESHOLDS
): WidthTier {
  if (width >= thresholds.threePane) return 3;
  if (width >= thresholds.twoPane) return 2;
  return 1;
}

/** 档位 + 是否已选会话 → 自动默认组合（未选永远甲） */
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
 * 当前档位下六个组合的可用性。
 * 「需先选会话」优先于「空间不足」：未选会话时空间再宽也不能进入乙/丙。
 */
export function layoutOptions(tier: WidthTier, hasSelection: boolean): LayoutOption[] {
  return WORKSPACE_LAYOUTS.map((layout) => {
    if (layout === "a") return { layout, available: true, reason: null };
    if (!hasSelection) {
      return { layout, available: false, reason: "needs-session" };
    }
    const paneCount = layout.length;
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
 * - 手选甲 → 仍为甲（甲不参与自动接管）；
 * - 跨档 → 新档位默认组合，manual 清空。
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
  if (previous.layout === "a") {
    return { layout: "a", manual: previous.manual };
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
