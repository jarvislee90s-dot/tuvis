// 四维分组趋势的纯层：排名 / 前五 + 其他 / 轴 / 路径 / 桶提示 —— 唯一出处。
//
// 消费方：`UsageTrendCard`（分组趋势卡）、`tests/usage/grouped-trend.test.tsx`。
// 纪律：
//  * 零 DOM、零测量：几何全部按 `viewBox` 数值坐标算，jsdom 也能直接断言（同 TrendChart §3 第 33 条）。
//  * 数值不截零：历史净更正可能为负，路径与轴按实际边界容纳；只有「无任何正量」才判空。
//  * 排名 = 窗口合计降序、同值按稳定 key 升序；前五 + 其他（逐桶对全部折叠组求和，守恒）。
//  * 独立轴看可见单项峰值；堆积轴看逐桶总峰值。两者都不把各系列峰值相加。
//  * 展开只拆明细：桶键、桶总量、堆积轴、总上沿路径在展开前后完全相等。
//  * 色序由排名决定（前五固定五种主题色、其他专用中性色）；模式 / 展开 / 语言不参与取色。
import { fmtTokens } from "@/lib/usage/format";
import type { Lang } from "@/lib/usage/lang";
import type { TFn } from "@/lib/usage/range";
import {
  OTHER_COLOR_VAR_PAIR,
  SERIES_BAR_VAR,
  SERIES_COLOR_VAR,
  TOP_N,
  paletteVarsAt,
  rankByTotal,
  signedStackBounds as signedBoundsOf,
  type TrendSeriesInput,
} from "@/lib/usage/trendGeometry";
import type { DistributionGroup, GroupedTrendSeries, UsageGroupedTrend } from "@/types/usageV2";

/** 前端专用的「其他」呈现键（与任何后端组 key 不可能相等：后端 key 不含 `usage:` 前缀）。 */
export const OTHER_SERIES_KEY = "usage:other";

/** 折叠前五数（共用纯层唯一出处）。 */
export const TREND_TOP_N = TOP_N;

/** 五种系列线色 + 其他专用中性色 + 总上沿色（`src/index.css` 浅深各一套）。 */
export const SERIES_COLOR_VARS = SERIES_COLOR_VAR;
/** 五种柱面色（线色的较亮配对，浅深各一套）。 */
export const SERIES_BAR_VARS = SERIES_BAR_VAR;
export const OTHER_COLOR_VAR = OTHER_COLOR_VAR_PAIR.line;
/** 「其他」柱面专用灰（与折线灰成对）。 */
export const OTHER_BAR_COLOR_VAR = OTHER_COLOR_VAR_PAIR.bar;
export const TOTAL_EDGE_COLOR_VAR = "var(--usage-total-edge)";

/**
 * 尾部真实组的线型（Task 4 fix round 1）：展开后第六名及以后不再与「其他」聚合层共用
 * 中性专色，而是循环前五色 + 稳定虚线；线型只由排名决定，换语言/模式不变。
 */
const TAIL_DASHES = ["6 3", "2 3", "9 3 2 3", "4 2", "1 3"] as const;

/** 布局常量：与旧 TrendChart 同一留白口径（左轴标签 / 首末标签不裁切）。 */
export const GROUPED_PAD = { l: 58, r: 20, t: 10, b: 20 } as const;
export const GROUPED_VIEW_W = 880;
export const GROUPED_VIEW_H = 200;
const AXIS_STEPS = [1, 2, 2.5, 5, 10] as const;
const MAX_X_LABELS = 14;

export type TrendMode = "stacked" | "separate";

/** 视图系列：后端系列 + 展示名 + 稳定色（线/柱成对）。 */
export interface TrendViewSeries extends GroupedTrendSeries {
  /** 排名决定的前五折线色 / 尾部循环色 / 其他专用中性色 */
  color: string;
  /** 排名决定的前五柱面色 / 尾部循环色 / 其他专用中性灰（柱图用） */
  barColor: string;
  /** 逐桶正分量和（>=0）与负分量和（<=0）：折叠 Other 同桶正负相抵时仍能拆两段 */
  positiveValues: number[];
  negativeValues: number[];
  /** 尾部真实组的稳定虚线；前五与聚合其他为 null（实线） */
  dash: string | null;
  /** 展示名（已做未知回退与工具/渠道上下文拼接） */
  name: string;
}

export interface GroupedTrendView {
  groupBy: DistributionGroup;
  granularity: "hour" | "day";
  buckets: UsageGroupedTrend["buckets"];
  /** 全部系列（按窗口合计降序、key 升序） */
  series: TrendViewSeries[];
  top: TrendViewSeries[];
  /** 第六名及以后逐桶求和的呈现层；组数 ≤ 5 时为 null */
  other: TrendViewSeries | null;
  /** 视图中是否存在任何正量（决定画图还是空态） */
  hasData: boolean;
  previousTotalTokens: number | null;
}

export interface AxisTicks {
  min: number;
  max: number;
  step: number;
  /** 从 min 到 max（含端点）的刻度值 */
  values: number[];
}

export interface TrendLayer {
  key: string;
  name: string;
  color: string;
  /** 尾部真实组的稳定虚线；其余为 null */
  dash: string | null;
  values: number[];
  /** 堆积层：本层下缘 / 上缘；独立层为 null */
  lower: number[] | null;
  upper: number[];
  linePath: string;
  /** 堆积层闭合带路径（同色渐变限定在带内）；独立层为 null */
  areaPath: string | null;
}

export interface GroupedTrendLayout {
  width: number;
  height: number;
  axis: AxisTicks;
  bucketKeys: string[];
  /** 每桶 x 坐标（与桶等长） */
  x: number[];
  y: (value: number) => number;
  baseY: number;
  layers: TrendLayer[];
  /** 总上沿路径（仅堆积模式绘制；独立模式为 null，摘要仍显示全量总量） */
  totalEdge: string | null;
  labelIndexes: number[];
}

// ── 展示名 ──────────────────────────────────────────────────────────────

const nonEmpty = (value: string | null | undefined): value is string =>
  typeof value === "string" && value.trim() !== "";

function toolsOf(series: GroupedTrendSeries, toolLabel: (id: string) => string): string {
  return [...new Set(series.sourceIds)].map(toolLabel).join(", ");
}

/**
 * 系列展示名（与分布卡的命名分派同口径，但不依赖分布行类型）：
 *  * tool：label 是工具 id → 调用方传 `toolLabel`（`usageAgentLabel`）；
 *  * model：`显示渠道 / 原始模型`，未指定附工具、可能混合附原始 provider（缺失退工具），空模型 → 未知模型；
 *  * billingProfile：显示名或「未指定渠道 / 渠道可能混合」i18n 文案；
 *  * project：原文，空项目 → 未知项目。
 */
export function groupedSeriesName(
  series: GroupedTrendSeries,
  groupBy: DistributionGroup,
  t: TFn,
  toolLabel: (toolId: string) => string = (id) => id
): string {
  if (groupBy === "tool") {
    return nonEmpty(series.label) ? toolLabel(series.label) : t("usage.label.unknownProvider");
  }
  if (groupBy === "project") {
    return nonEmpty(series.label) ? series.label : t("usage.label.unknownProject");
  }
  if (groupBy === "billingProfile") {
    switch (series.channelKind) {
      case "unassigned":
        return t("usage.label.unassignedChannel");
      case "ambiguous":
        return t("usage.label.ambiguousChannel");
      default: {
        if (nonEmpty(series.displayProvider)) return series.displayProvider;
        // 后端未指定/可能混合把 i18n 键放进 label；其它渠道的 label 是显示名/原始 provider。
        if (nonEmpty(series.label)) {
          return series.label.startsWith("usage.") ? t(series.label) : series.label;
        }
        return t("usage.label.unknownProvider");
      }
    }
  }
  // model 维度
  const model =
    series.displayModelName ??
    (nonEmpty(series.modelId) ? series.modelId : t("usage.label.unknownModel"));
  const evidence = [...new Set(series.observedProviders ?? [])].join(", ");
  switch (series.channelKind) {
    case "unassigned": {
      const tools = toolsOf(series, toolLabel);
      return `${tools ? `${t("usage.label.unassignedChannel")} · ${tools}` : t("usage.label.unassignedChannel")} / ${model}`;
    }
    case "ambiguous": {
      const context = evidence || toolsOf(series, toolLabel);
      return `${context ? `${t("usage.label.ambiguousChannel")} · ${context}` : t("usage.label.ambiguousChannel")} / ${model}`;
    }
    case "billingProfile":
    case "alias":
    case "provider":
    default:
      return nonEmpty(series.displayProvider) ? `${series.displayProvider} / ${model}` : model;
  }
}

// ── 视图（排名 + 前五 + 其他）───────────────────────────────────────────

/** 窗口合计降序、同值按 key 升序；`totalTokens` 以后端给的为准（缺省时按 values 求和）。 */
function rankedSeries(data: UsageGroupedTrend): GroupedTrendSeries[] {
  return rankByTotal(
    data.series.map((series) => ({
      ...series,
      totalTokens:
        Number.isFinite(series.totalTokens) && series.totalTokens !== 0
          ? series.totalTokens
          : series.values.reduce((total, value) => total + value, 0),
    })),
    (item) => item.totalTokens
  );
}

function numbersOf(values: readonly number[] | undefined): number[] {
  return Array.isArray(values) ? values.map((value) => (Number.isFinite(value) ? value : 0)) : [];
}

export function buildGroupedTrendView(
  data: UsageGroupedTrend | null | undefined,
  t: TFn = (key) => key,
  toolLabel?: (toolId: string) => string
): GroupedTrendView {
  const empty: GroupedTrendView = {
    groupBy: data?.groupBy ?? "model",
    granularity: data?.granularity ?? "day",
    buckets: [],
    series: [],
    top: [],
    other: null,
    hasData: false,
    previousTotalTokens: data?.previousTotalTokens ?? null,
  };
  if (!data || !Array.isArray(data.buckets) || data.buckets.length === 0) return empty;

  const ranked = rankedSeries(data).map((series, index) => {
    const tail = index >= TREND_TOP_N;
    const values = numbersOf(series.values).slice(0, data.buckets.length);
    // 前五保留主题变量（深线 + 亮柱成对）；尾部统一取 paletteVarsAt 的成对
    // .line/.bar（冷/暖坡真色）。绝不把 var(--...) 送进插值，也不循环前五色。
    const pair = tail ? paletteVarsAt(index, data.series.length) : null;
    return {
      ...series,
      values,
      color: tail ? pair!.line : SERIES_COLOR_VARS[index],
      barColor: tail ? pair!.bar : SERIES_BAR_VARS[index],
      positiveValues: values.map((value) => (value > 0 ? value : 0)),
      negativeValues: values.map((value) => (value < 0 ? value : 0)),
      dash: tail ? TAIL_DASHES[(index - TREND_TOP_N) % TAIL_DASHES.length] : null,
      name: groupedSeriesName(series, data.groupBy, t, toolLabel),
    };
  });
  const top = ranked.slice(0, TREND_TOP_N);
  const rest = ranked.slice(TREND_TOP_N);
  const other: TrendViewSeries | null =
    rest.length > 0
      ? {
          key: OTHER_SERIES_KEY,
          label: t("usage.trend.other"),
          name: t("usage.trend.other"),
          color: OTHER_COLOR_VAR,
          barColor: OTHER_BAR_COLOR_VAR,
          dash: null,
          sourceIds: [...new Set(rest.flatMap((s) => s.sourceIds))].sort(),
          billingProfileId: null,
          attributionKind: "unknown",
          channelKey: null,
          channelKind: null,
          displayProvider: null,
          observedProvider: null,
          observedProviders: [],
          hasEmptyProvider: false,
          modelId: null,
          totalTokens: rest.reduce((total, s) => total + s.totalTokens, 0),
          values: data.buckets.map((_, index) =>
            rest.reduce((total, s) => total + (s.values[index] ?? 0), 0)
          ),
          // 尾部折叠须保留正负分量：同桶 +4/-4 相抵时净值 0，但灰段仍分两向。
          positiveValues: data.buckets.map((_, index) =>
            rest.reduce((total, s) => total + (s.positiveValues[index] ?? 0), 0)
          ),
          negativeValues: data.buckets.map((_, index) =>
            rest.reduce((total, s) => total + (s.negativeValues[index] ?? 0), 0)
          ),
        }
      : null;

  const hasData =
    data.buckets.some((bucket) => bucket.totalTokens > 0) ||
    ranked.some((series) => series.values.some((value) => value !== 0));

  return {
    groupBy: data.groupBy,
    granularity: data.granularity,
    buckets: data.buckets.map((bucket) => ({
      ...bucket,
      totalTokens: Number.isFinite(bucket.totalTokens) ? bucket.totalTokens : 0,
    })),
    series: ranked,
    top,
    other,
    hasData,
    previousTotalTokens: data.previousTotalTokens,
  };
}

/**
 * 把 Token 视图的可见层映射成共用柱基元输入（柱面亮色 + 正负分量）。
 * 折叠堆积 = 前五 + Other；展开 = 全部系列；独立模式 = 前五（Other 只在提示里）。
 * 几何层不认识 Token / 费用，调用方只传已经算好的数值。
 */
export function barSeriesOf(
  view: GroupedTrendView,
  mode: TrendMode,
  expanded: boolean
): TrendSeriesInput[] {
  const stacked = mode === "stacked";
  const visible: TrendViewSeries[] = stacked
    ? expanded
      ? view.series
      : view.other
        ? [...view.top, view.other]
        : view.top
    : expanded
      ? view.series
      : view.top;
  return visible.map((series) => ({
    key: series.key,
    values: series.values,
    positiveValues: series.positiveValues,
    negativeValues: series.negativeValues,
    color: series.barColor,
    isOther: series.key === OTHER_SERIES_KEY,
  }));
}

/** 逐桶总量（以 `buckets[].totalTokens` 为准）。 */
export function bucketTotals(view: GroupedTrendView): number[] {
  return view.buckets.map((bucket) => bucket.totalTokens);
}

/** 原始单项峰值（独立模式轴的下界依据）：所有系列在所有桶的最大值。 */
export function rawSeriesPeak(view: GroupedTrendView, expanded: boolean): number {
  const layers = expanded ? view.series : view.top;
  return layers.reduce(
    (peak, series) => series.values.reduce((inner, value) => Math.max(inner, value), peak),
    0
  );
}

/** 原始逐桶总峰值（堆积模式摘要峰值的使用口径；轴另见 `fullStackBounds`）。 */
export function rawStackPeak(view: GroupedTrendView): number {
  return view.buckets.reduce((peak, bucket) => Math.max(peak, bucket.totalTokens), 0);
}

/**
 * 全量稳定正负外沿：柱体正段向上、负段向下各自累计，轴必须同时覆盖
 * 逐桶正分量和与负分量和。旧实现按净值顺序累加，会把尾部 `+4/-4` 的负分量
 * 埋进净值（轴下界被错误算成 0）；折叠与展开共用此边界 ⇒ 同轴不跳变。
 */
export function fullStackBounds(view: GroupedTrendView): { min: number; max: number } {
  return signedBoundsOf(
    view.series.map((series) => ({
      key: series.key,
      values: series.values,
      positiveValues: series.positiveValues,
      negativeValues: series.negativeValues,
      color: series.barColor,
    })),
    view.buckets.length
  );
}

/** 把共用纯层的正负外沿计算暴露给 Token / 费用调用方（不依赖 Token 类型）。 */
export function signedStackBoundsOf(
  series: readonly TrendSeriesInput[],
  bucketCount: number
): { min: number; max: number } {
  return signedBoundsOf(series, bucketCount);
}

// ── 轴 ──────────────────────────────────────────────────────────────────

/** 取够覆盖 `raw` 的 1/2/2.5/5/10 × 10^n 步长；负数也走同一数量级（向上向外）。 */
function niceStep(raw: number): number {
  if (!Number.isFinite(raw) || raw <= 0) return 1;
  const base = 10 ** Math.floor(Math.log10(raw));
  return (AXIS_STEPS.find((n) => n * base >= raw) ?? 10) * base;
}

/**
 * 轴：向下取整到步长、向上取整到刻度（不截值）。正常非负数据 `[0, max]`；
 * 历史净更正为负时容纳实际边界（`min < 0`）。零数据时给 `[0, 1]`，避免除零。
 */
export function axisFor(values: readonly number[], tickCount = 4): AxisTicks {
  const finite = values.filter((value) => Number.isFinite(value));
  const minRaw = Math.min(0, ...finite);
  const maxRaw = Math.max(0, ...finite);
  if (maxRaw === minRaw) {
    return { min: 0, max: 1, step: 1, values: [0, 1] };
  }
  const step = niceStep(Math.max(maxRaw - minRaw, 1) / Math.max(1, tickCount));
  // 稍微留头：让峰线/上沿不贴顶（旧 TrendChart 的 `*1.04` 同义）
  const max = Math.ceil((maxRaw * 1.02) / step) * step;
  const min = minRaw < 0 ? Math.floor((minRaw * 1.02) / step) * step : 0;
  const ticks: number[] = [];
  for (let value = min; value <= max + step / 2; value += step) ticks.push(value);
  return { min, max, step, values: ticks };
}

// ── 路径 ────────────────────────────────────────────────────────────────

const n2 = (value: number): number => Number(value.toFixed(2));

/**
 * 无过冲的单调三次曲线（两点间控制点 y 贴端值，横向取中点）：上缘与下缘使用同一条曲线，
 * 因为两者的 x 相同、y 端点不同——只要 x 一样，填充带就不会交叉。两点走直线。
 */
export function smoothPath(points: readonly { x: number; y: number }[]): string {
  if (points.length === 0) return "";
  let d = `M ${n2(points[0].x)} ${n2(points[0].y)}`;
  if (points.length === 1) return d;
  if (points.length === 2) {
    return `${d} L ${n2(points[1].x)} ${n2(points[1].y)}`;
  }
  for (let i = 0; i < points.length - 1; i += 1) {
    const a = points[i];
    const b = points[i + 1];
    const mx = n2((a.x + b.x) / 2);
    d += ` C ${mx} ${n2(a.y)}, ${mx} ${n2(b.y)}, ${n2(b.x)} ${n2(b.y)}`;
  }
  return d;
}

/** 观察时长的标签抽稀：≤ 14 全出，否则按步长，首末必显（桶一个不丢）。 */
export function labelIndexesOf(n: number, max = MAX_X_LABELS): number[] {
  if (n <= 0) return [];
  if (n <= max) return Array.from({ length: n }, (_, i) => i);
  const step = Math.ceil(n / max);
  const out: number[] = [];
  for (let i = 0; i < n - 1; i += step) out.push(i);
  out.push(n - 1);
  return out;
}

function xOf(index: number, n: number, width: number): number {
  // 等宽槽中心：首末各留半槽，柱/刻度/命中/光标同中心且首末不越界（本轮修复项）。
  const inner = Math.max(0, width - GROUPED_PAD.l - GROUPED_PAD.r);
  if (n <= 0) return GROUPED_PAD.l;
  return GROUPED_PAD.l + (inner * (index + 0.5)) / n;
}

// ── 布局 ────────────────────────────────────────────────────────────────

function layerOf(
  series: TrendViewSeries,
  lower: number[] | null,
  upper: number[],
  x: number[],
  y: (n: number) => number,
  stacked: boolean
): TrendLayer {
  const upperPoints = upper.map((value, index) => ({ x: x[index], y: y(value) }));
  const linePath = smoothPath(upperPoints);
  let areaPath: string | null = null;
  if (stacked && lower) {
    const lowerPath = smoothPath(
      lower.map((value, index) => ({ x: x[index], y: y(value) })).reverse()
    );
    areaPath = `${linePath}${lowerPath.replace(/^M/, " L")} Z`;
  }
  return {
    key: series.key,
    name: series.name,
    color: series.color,
    dash: series.dash,
    values: [...series.values],
    lower: lower ? [...lower] : null,
    upper: [...upper],
    linePath,
    areaPath,
  };
}

/**
 * 布局：轴（独立看可见单项峰值 / 堆积看逐桶总峰值）、x 投影、层、总上沿路径、标签下标。
 *
 * 展开语义：`expanded=false` 时层 = 前五 + 其他（堆积图六层）；`true` 时层 = 全部系列。
 * **总上沿与轴只由桶总量 / 全量系列决定，与展开无关**（展开前后完全相等）。
 * 独立模式不画总上沿（`totalEdge = null`），层 = 可见系列；摘要由调用方显示全量总量。
 */
export function layoutGroupedTrend(
  view: GroupedTrendView,
  mode: TrendMode,
  expanded: boolean,
  width: number = GROUPED_VIEW_W,
  height: number = GROUPED_VIEW_H
): GroupedTrendLayout {
  const n = view.buckets.length;
  const stacked = mode === "stacked";
  const totals = bucketTotals(view);
  // 独立折叠：只画前五；Other 仅保留在提示里，不参与绘制与定标（Task 4 fix round 1）。
  // 堆积折叠：前五 + 其他（其他是真实层，必须参与累计与总量）。
  const visible = stacked
    ? expanded
      ? view.series
      : view.other
        ? [...view.top, view.other]
        : view.top
    : expanded
      ? view.series
      : view.top;

  // 先算堆积上缘（历史净更正可能让某层低于 0），轴再按实际路径边界定标；
  // 独立模式按可见系列值定标。两种情况都不把各系列峰值相加。
  const stackUppers: number[][] = [];
  if (stacked) {
    let lower = new Array<number>(n).fill(0);
    for (const series of visible) {
      const upper = series.values.map((value, index) => (lower[index] ?? 0) + value);
      stackUppers.push(upper);
      lower = upper;
    }
  }
  // 堆积轴用**全量**累计边界（折叠/展开共用），避免展开时轴跳变或全量层出界。
  const fullBounds = stacked ? fullStackBounds(view) : null;
  const axisValues = fullBounds
    ? [fullBounds.min, fullBounds.max]
    : visible.flatMap((s) => s.values);
  const axis = axisFor(axisValues);
  const x = Array.from({ length: n }, (_, i) => xOf(i, n, width));
  const innerH = Math.max(0, height - GROUPED_PAD.t - GROUPED_PAD.b);
  const baseY = GROUPED_PAD.t + innerH;
  const span = axis.max - axis.min;
  const y = (value: number): number =>
    GROUPED_PAD.t + (span > 0 ? innerH * (1 - (value - axis.min) / span) : innerH);

  const layers: TrendLayer[] = [];
  if (stacked) {
    let lower = new Array<number>(n).fill(0);
    visible.forEach((series, index) => {
      layers.push(layerOf(series, lower, stackUppers[index], x, y, true));
      lower = stackUppers[index];
    });
  } else {
    for (const series of visible) {
      layers.push(layerOf(series, null, series.values, x, y, false));
    }
  }

  const totalEdge =
    stacked && n > 0
      ? smoothPath(totals.map((value, index) => ({ x: x[index], y: y(value) })))
      : null;

  return {
    width,
    height,
    axis,
    bucketKeys: view.buckets.map((bucket) => bucket.key),
    x,
    y,
    baseY,
    layers,
    totalEdge,
    labelIndexes: labelIndexesOf(n),
  };
}

// ── 提示 ────────────────────────────────────────────────────────────────

export interface BucketTipRow {
  key: string;
  label: string;
  /** 图例色（折线模式 = 折线色） */
  color: string;
  /** 柱面亮色（堆积提示/图例用；独立模式与 color 同） */
  barColor: string;
  /** 尾部真实组的稳定虚线；其余为 null */
  dash: string | null;
  /** 带符号净值 */
  value: number;
  /** 正负分量明细（仅 Other 同桶相抵时非空）：提示保留方向，不用净值 0 冒充无数据 */
  components?: { positive: number; negative: number };
}

export interface BucketTip {
  key: string;
  /** 完整时间：小时档 `YYYY-MM-DD HH:00–HH:59`，日档 `YYYY-MM-DD` */
  fullLabel: string;
  total: number;
  rows: BucketTipRow[];
}

/** 桶键 → 完整本地时间（键语义：`YYYY-MM-DD` 或 `YYYY-MM-DDTHH`）。 */
export function fullBucketLabel(key: string, granularity: "hour" | "day"): string {
  if (granularity === "hour") {
    const [date, hour] = key.split("T");
    if (!date || !hour) return key;
    const hh = hour.slice(0, 2);
    return `${date} ${hh}:00–${hh}:59`;
  }
  return key;
}

/**
 * 同桶提示：总计恒显示（0 也显示）；折叠态列出前五 + 其他，展开态列全部明细；
 * 值 ≤ 0 的项省略（历史净更正为负的项不伪造条目），其他层只拆成员不重复合计。
 */
export function bucketTip(
  view: GroupedTrendView,
  index: number,
  expanded: boolean,
  t: TFn = (key) => key,
  lang: Lang = "zh"
): BucketTip {
  const bucket = view.buckets[index];
  const total = bucket?.totalTokens ?? 0;
  if (!bucket) {
    return { key: "", fullLabel: "", total: 0, rows: [] };
  }
  const candidates = expanded ? view.series : view.other ? [...view.top, view.other] : view.top;
  const rows: BucketTipRow[] = candidates
    .map((series) => {
      const positive = series.positiveValues[index] ?? 0;
      const negative = series.negativeValues[index] ?? 0;
      const isOther = series.key === OTHER_SERIES_KEY;
      return {
        key: series.key,
        label: isOther ? t("usage.trend.other") : series.name,
        color: series.color,
        barColor: series.barColor,
        dash: series.dash,
        value: series.values[index] ?? 0,
        // 同桶 +4/-4 相抵时净值 0，但灰段仍分两向 ⇒ 保留行与分量明细。
        components: isOther && positive > 0 && negative < 0 ? { positive, negative } : undefined,
      } satisfies BucketTipRow;
    })
    // 「仅不列 0」：历史净更正为负的项必须保留并在提示里带符号显示；Other 相抵也保留。
    .filter((row) => row.value !== 0 || row.components !== undefined);
  void lang;
  return {
    key: bucket.key,
    fullLabel: fullBucketLabel(bucket.key, view.granularity),
    total,
    rows,
  };
}

/**
 * 带符号的 Token 文案：负值保留 `-`（`fmtTokens` 对 ≤0 一律返回 "0"，
 * 不能用于历史净更正 / 差额场景）；0 仍显示 "0"。
 */
export function fmtSignedTokens(value: number, lang: Lang = "zh"): string {
  if (!Number.isFinite(value)) return "0";
  return value < 0 ? `-${fmtTokens(-value, lang)}` : fmtTokens(value, lang);
}

/** 提示里的数值文案（带符号的万/亿缩写，与看板其它 Token 位同口径）。 */
export function tipValue(value: number, lang: Lang = "zh"): string {
  return fmtSignedTokens(value, lang);
}

// ── 提示定位（Task 4 fix rounds 2–3）────────────────────────────────────

/** 提示首选最大宽度与锚点间隔（px；与组件布局一致）。 */
export const TOOLTIP_MAX_WIDTH = 320;
export const TOOLTIP_GAP = 8;

export interface TooltipPlacement {
  /** 相对绘图区域容器左边缘的像素位置（left 样式值） */
  left: number;
  /** maxWidth（px）：容器过窄时收窄，保证左右都不越界 */
  width: number;
  /** translateX 百分比：-100 表示右缘对齐到 left（左翻），0 表示左缘对齐 */
  translateX: 0 | -100;
  /** 右翻 / 左翻 / 两侧都不够时夹紧 */
  side: "right" | "left" | "clamped";
}

/**
 * 提示横向定位：先按首选宽度（默认 320）判断哪一侧放得下，放不下就翻边；
 * 左翻返回 `left = anchor - gap` + `translateX(-100%)`，实际右缘恒为 `anchor - gap`
 * ——**不按固定 320 预留间隙**，实际宽度更窄时不会多留空白。
 * 两侧都放不下首选宽度时夹紧：宽度 = min(首选宽, 容器 - 2×间隔)，**永不超过首选宽**
 * （否则 670 容器会给到 654，长提示遮满绘图区）；位置先贴近锚点，再被容器内边界夹紧：
 * 锚点在左半 → 右翻并左移到右边界内；锚点在右半 → 左翻并右移到左边界内。
 *
 * 例：容器 670、锚点 54%（361.8）、提示 320、间隔 8 → 右侧需要 689.8 越界；
 * 左侧可用 345.8，返回 left=353.8、translateX=-100（右缘 = 353.8 = anchor-8）、
 * maxWidth=320。容器 670、锚点 335 → 两侧各只剩 319 < 320，夹紧为 width=320、
 * left=342（右翻，右缘贴 670-8）。容器 200、锚点 60 → 宽度 184，左缘夹在 8。
 */
export function tooltipPlacement(
  anchorX: number,
  containerWidth: number,
  tooltipWidth: number = TOOLTIP_MAX_WIDTH,
  gap: number = TOOLTIP_GAP
): TooltipPlacement {
  const safeGap = Number.isFinite(gap) ? Math.max(0, gap) : TOOLTIP_GAP;
  const limit = Number.isFinite(containerWidth) ? Math.max(0, containerWidth) : 0;
  const prefer = Math.max(
    0,
    Number.isFinite(tooltipWidth) ? Math.min(tooltipWidth, limit - safeGap * 2) : TOOLTIP_MAX_WIDTH
  );
  const anchor = Number.isFinite(anchorX) ? Math.min(Math.max(0, anchorX), limit) : 0;

  const rightLeft = anchor + safeGap;
  const rightAvail = limit - safeGap - rightLeft;
  if (prefer <= rightAvail) {
    return { left: rightLeft, width: prefer, translateX: 0, side: "right" };
  }
  const leftAvail = anchor - safeGap * 2;
  if (prefer <= leftAvail) {
    return { left: anchor - safeGap, width: prefer, translateX: -100, side: "left" };
  }
  // 两侧都放不下首选宽度：宽度只收窄不放大（min(首选宽, 容器 - 2×间隔)），
  // 位置先贴近锚点、再被容器内边界夹紧，长提示不会遮满绘图区。
  const width = Math.max(0, Math.min(prefer, limit - safeGap * 2));
  if (anchor <= limit / 2) {
    // 锚点在左半：右翻贴近锚点，右侧放不下则整体左移贴住右边界。
    const maxLeft = Math.max(safeGap, limit - safeGap - width);
    const left = Math.min(Math.max(safeGap, rightLeft), maxLeft);
    return { left, width, translateX: 0, side: "clamped" };
  }
  // 锚点在右半：左翻贴近锚点，左侧放不下则整体右移贴住左边界。
  const rightEdge = Math.min(limit - safeGap, Math.max(anchor - safeGap, safeGap + width));
  return { left: rightEdge, width, translateX: -100, side: "clamped" };
}
