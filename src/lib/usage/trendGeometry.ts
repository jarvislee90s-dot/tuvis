// 共用图形纯层：成对配色 + SVG 柱基元 —— 与 Token / 费用 / 计价 / DOM 完全解耦。
//
// 消费方：`groupedTrend.ts`（Token 适配）、未来的 `costTrend.ts`（费用适配）、
// `tests/usage/trend-geometry.test.ts`。
//
// 纪律（2026-12-09 增量设计「共用排名、颜色、几何与提示」）：
//  * 数值一律为纯 number（Token 用原生数，费用在图外把定点金额拆成整数/浮点再入图）；
//  * 柱从零轴分向堆积：正值向上、负值向下；段高 = 起止坐标差的绝对值，不造零值/薄段高度；
//  * 尾部由全量排名一次定色：前五固定，冷坡 floor(n/2) / 暖坡其余，超示例色数在色坡内插值；
//  * 折线色（深）与柱面色（亮）成对提供，浅/深主题各有变量版本，不在柱段内画渐变；
//  * 折叠 Other 只是呈现层：可拆成同色正负两段，但净量、槽位、全量正负外沿不随展开改变。

/** 固定前五数。 */
export const TOP_N = 5;

/** 精确色对来自最终交互 HTML（左=折线深，右=柱面亮）。 */
export interface ColorPair {
  line: string;
  bar: string;
}

export const TREND_PALETTE: readonly ColorPair[] = [
  { line: "#aa3652", bar: "#de667b" },
  { line: "#946b15", bar: "#edce83" },
  { line: "#39734b", bar: "#beddba" },
  { line: "#426ea1", bar: "#aac3df" },
  { line: "#7a43a6", bar: "#b885d5" },
] as const;

/** 尾部冷/暖色坡锚点：线色与柱色同阶，不在柱段内渐变。 */
export const TAIL_COOL_RAMP: readonly ColorPair[] = [
  { line: "#505aa0", bar: "#979eda" },
  { line: "#715a8d", bar: "#a89ac9" },
  { line: "#845395", bar: "#c199ce" },
] as const;
export const TAIL_WARM_RAMP: readonly ColorPair[] = [
  { line: "#a24f72", bar: "#d58eaa" },
  { line: "#a24f50", bar: "#e7a2a2" },
  { line: "#a95e34", bar: "#eead85" },
] as const;

/** 仅聚合「其他」专用中性灰（未知身份按各自身份参排，不预设为灰）。 */
export const OTHER_COLOR_PAIR: ColorPair = { line: "#7d8799", bar: "#c0c6d0" };

/** 主题变量版本（浅深各一套，定义在 `src/index.css`；同一 rank 取同一语义）。 */
export const SERIES_COLOR_VAR = [
  "var(--usage-series-1)",
  "var(--usage-series-2)",
  "var(--usage-series-3)",
  "var(--usage-series-4)",
  "var(--usage-series-5)",
] as const;
export const SERIES_BAR_VAR = [
  "var(--usage-series-1-bar)",
  "var(--usage-series-2-bar)",
  "var(--usage-series-3-bar)",
  "var(--usage-series-4-bar)",
  "var(--usage-series-5-bar)",
] as const;
export const OTHER_COLOR_VAR_PAIR: ColorPair = {
  line: "var(--usage-series-other)",
  bar: "var(--usage-series-other-bar)",
};
export const TAIL_COOL_VAR_RAMP: readonly ColorPair[] = [
  { line: "var(--usage-tail-cool-1)", bar: "var(--usage-tail-cool-1-bar)" },
  { line: "var(--usage-tail-cool-2)", bar: "var(--usage-tail-cool-2-bar)" },
  { line: "var(--usage-tail-cool-3)", bar: "var(--usage-tail-cool-3-bar)" },
] as const;
export const TAIL_WARM_VAR_RAMP: readonly ColorPair[] = [
  { line: "var(--usage-tail-warm-1)", bar: "var(--usage-tail-warm-1-bar)" },
  { line: "var(--usage-tail-warm-2)", bar: "var(--usage-tail-warm-2-bar)" },
  { line: "var(--usage-tail-warm-3)", bar: "var(--usage-tail-warm-3-bar)" },
] as const;

/** RGB 通道插值（与 HTML `mixInk` 同义，返回 `#rrggbb`）。 */
export function mixInk(from: string, to: string, amount: number): string {
  const channels = [1, 3, 5].map((offset) => {
    const a = parseInt(from.slice(offset, offset + 2), 16);
    const b = parseInt(to.slice(offset, offset + 2), 16);
    return Math.round(a + (b - a) * amount)
      .toString(16)
      .padStart(2, "0");
  });
  return `#${channels.join("")}`;
}

/**
 * 通用排名：指标合计降序、平手按稳定 key 升序；不按译名或逐桶排序。
 * Token 传净 Token 合计、费用传所选币种的精确已估金额（不按展示舍入）。
 */
export function rankByTotal<T extends { key?: string }>(
  items: readonly T[],
  totalOf: (item: T) => number
): T[] {
  return [...items].sort(
    (a, b) => totalOf(b) - totalOf(a) || String(a.key ?? "").localeCompare(String(b.key ?? ""))
  );
}

/** 色坡取样：锚点数 ≤ 3 直接取锚点，超过按位置线性插值（线色/柱色同阶）。 */
export function sampleRamp(ramp: readonly ColorPair[], index: number, count: number): ColorPair {
  if (count <= ramp.length) return ramp[Math.max(0, Math.min(index, count - 1))];
  const end = ramp.length - 1;
  const position = (Math.max(0, Math.min(index, count - 1)) * end) / (count - 1);
  const low = Math.floor(position);
  const high = Math.min(end, low + 1);
  return {
    line: mixInk(ramp[low].line, ramp[high].line, position - low),
    bar: mixInk(ramp[low].bar, ramp[high].bar, position - low),
  };
}

/**
 * 排名定色：前五固定色对；尾部冷色 floor(n/2)、暖色其余，差不超过 1；
 * 冷坡在前五后接紫过渡、暖坡再灰粉到暖橙，不跳回鲜红。
 */
export function paletteAt(rank: number, count: number): ColorPair {
  if (rank < TOP_N) return TREND_PALETTE[rank];
  const extra = count - TOP_N;
  const index = rank - TOP_N;
  const coolCount = Math.floor(extra / 2);
  const warmCount = extra - coolCount;
  return index < coolCount
    ? sampleRamp(TAIL_COOL_RAMP, index, coolCount)
    : sampleRamp(TAIL_WARM_RAMP, index - coolCount, warmCount);
}

/**
 * 主题变量版排名定色：前五取主题变量；尾部**必须**返回真实可解析的色值
 * （从真色坡取样），不能把 `var(--...)` 送进 `mixInk` 得到 NaN 或无效颜色。
 * 浅深主题各用一套真色坡，调用方按主题选择；Token/费用图均直接消费 hex。
 */
export function paletteVarsAt(
  rank: number,
  count: number,
  ramp: { cool: readonly ColorPair[]; warm: readonly ColorPair[] } = {
    cool: TAIL_COOL_RAMP,
    warm: TAIL_WARM_RAMP,
  }
): ColorPair {
  if (rank < TOP_N) {
    return { line: SERIES_COLOR_VAR[rank], bar: SERIES_BAR_VAR[rank] };
  }
  const extra = count - TOP_N;
  const index = rank - TOP_N;
  const coolCount = Math.floor(extra / 2);
  const warmCount = extra - coolCount;
  // 真色坡（hex）取样：超过单侧三色时样条插值仍产出可解析的真实色值。
  return index < coolCount
    ? sampleRamp(ramp.cool, index, coolCount)
    : sampleRamp(ramp.warm, index - coolCount, warmCount);
}

// ── 柱几何（不依赖 Token / 费用）─────────────────────────────────────────

/** 入图的最小系列：只有数值和渲染色，不含身份元数据。 */
export interface TrendSeriesInput {
  key: string;
  /** 与桶序对齐的带符号净值；净更正可能为负，求和恒等于桶净量 */
  values: readonly number[];
  /**
   * 逐桶正分量和（>= 0）与负分量和（<= 0）。普通系列省略 ⇒ 从 values 派生；
   * 「其他」聚合层的正负可能同桶相抵（净值 0），必须显式给出两份分量以拆灰段。
   */
  positiveValues?: readonly number[];
  negativeValues?: readonly number[];
  /** 柱面颜色（Token 取亮色变量，费用取主题蓝/对应排名亮色） */
  color: string;
  /** 是否聚合其他层（同色正负两段，图例仍只一条） */
  isOther?: boolean;
}

/** 柱段：从零轴分向堆积后的一段，含真实值、坐标与细白分隔位置。 */
export interface BarSegment {
  key: string;
  value: number;
  color: string;
  isOther: boolean;
  /** +1 向上，-1 向下 */
  direction: 1 | -1;
  /** 数据坐标：本段下缘 / 上缘（负值方向 lower=0、upper<0） */
  lower: number;
  upper: number;
  /** SVG 坐标：段起止 y（yStart 恒为零轴）与像素高度（非负） */
  yStart: number;
  yEnd: number;
  height: number;
  /** 需要细白分隔时的 y；首段/null 值不画 */
  separatorY: number | null;
}

/** 单桶柱：段序列 + 全量净值 + 正负外沿（净额 ≠ 柱高/正和）。 */
export interface BarColumn {
  x: number;
  /** 柱左缘与宽度（等宽槽居中的实际矩形） */
  left: number;
  width: number;
  net: number;
  positiveTop: number;
  negativeBottom: number;
  segments: BarSegment[];
}

/** 全量稳定累计边界：折叠/展开共用，轴在展开前后不跳变。 */
export function signedStackBounds(
  series: readonly TrendSeriesInput[],
  bucketCount: number
): { min: number; max: number } {
  if (bucketCount <= 0) return { min: 0, max: 0 };
  let min = 0;
  let max = 0;
  const positive = new Array<number>(bucketCount).fill(0);
  const negative = new Array<number>(bucketCount).fill(0);
  for (const item of series) {
    for (let i = 0; i < bucketCount; i += 1) {
      if (item.positiveValues || item.negativeValues) {
        positive[i] += item.positiveValues?.[i] ?? 0;
        negative[i] += item.negativeValues?.[i] ?? 0;
      } else {
        const value = Number.isFinite(item.values[i]) ? item.values[i] : 0;
        if (value >= 0) positive[i] += value;
        else negative[i] += value;
      }
      min = Math.min(min, negative[i]);
      max = Math.max(max, positive[i]);
    }
  }
  return { min, max };
}

/**
 * 柱宽：等宽槽居中、单桶不越界，上限 72（与最终 HTML 同口径）。
 * 首末槽中心到绘图区边界距离为 `slot/2`，柱半宽不得超过它，
 * 否则首末柱会越过轴刻度/命中区（本轮修复项）。
 */
export function barWidthOf(
  spacing: number,
  bucketCount: number,
  edge?: { left: number; right: number }
): number {
  if (!Number.isFinite(spacing) || spacing <= 0) return 0;
  const step = bucketCount > 1 ? spacing : spacing * 2;
  let width = Math.min(72, step * 0.66);
  if (edge) {
    const available = Math.min(edge.left, edge.right) * 2;
    if (Number.isFinite(available) && available > 0) width = Math.min(width, available);
  }
  return width;
}

/**
 * 等宽槽中心：首末各留半槽，柱/刻度/命中/光标同中心，首末柱不越界。
 * `left/right` 为绘图区边界，`n` 为桶数。
 */
export function equalSlotCenters(n: number, left: number, right: number): number[] {
  if (n <= 0) return [];
  const span = Math.max(0, right - left);
  const slot = span / n;
  return Array.from({ length: n }, (_, i) => left + slot * (i + 0.5));
}

/**
 * 把纯数值系列投影为逐桶柱：正从 0 向上累计、负从 0 向下累计；
 * 每段 y 坐标由调用方的 `y(value)` 给出（零轴 = y(0)），高度取坐标差绝对值。
 */
export function buildBarColumns(options: {
  series: readonly TrendSeriesInput[];
  bucketCount: number;
  x: readonly number[];
  width: number;
  y: (value: number) => number;
}): BarColumn[] {
  const { series, bucketCount, x, width, y } = options;
  if (bucketCount <= 0) return [];
  const leftHalf = width / 2;
  return Array.from({ length: bucketCount }, (_, index) => {
    const segments: BarSegment[] = [];
    let positive = 0;
    let negative = 0;
    // 每个方向上首段不画分隔（细白线只在段与段之间）。
    let positiveStacked = false;
    let negativeStacked = false;
    for (const item of series) {
      const value = Number.isFinite(item.values[index]) ? item.values[index] : 0;
      // 显式正负分量（折叠 Other 的同桶相抵情形）：按方向逐份入栈，净值只作守恒校验。
      const explicitPositive = item.positiveValues?.[index] ?? 0;
      const explicitNegative = item.negativeValues?.[index] ?? 0;
      if (item.positiveValues || item.negativeValues) {
        for (const component of [explicitPositive, explicitNegative]) {
          if (component === 0) continue;
          const direction: 1 | -1 = component > 0 ? 1 : -1;
          const lower = direction === 1 ? positive : negative;
          const upper = lower + component;
          // 段内沿：从本段下缘 y(lower) 到上缘 y(upper)，两段接续不重叠。
          const yStart = y(lower);
          const yEnd = y(upper);
          const height = Math.abs(yStart - yEnd);
          const stacked = direction === 1 ? positiveStacked : negativeStacked;
          segments.push({
            key: item.key,
            value: component,
            color: item.color,
            isOther: item.isOther === true,
            direction,
            lower,
            upper,
            yStart,
            yEnd,
            height,
            separatorY: stacked && height >= 1 ? yStart : null,
          });
          if (direction === 1) {
            positive = upper;
            positiveStacked = true;
          } else {
            negative = upper;
            negativeStacked = true;
          }
        }
        continue;
      }
      if (value === 0) continue;
      const direction: 1 | -1 = value > 0 ? 1 : -1;
      const lower = direction === 1 ? positive : negative;
      const upper = lower + value;
      // 段内沿：从 y(lower) 到 y(upper)，正负都只占自己那一段，不整体从零轴起覆盖前段。
      const yStart = y(lower);
      const yEnd = y(upper);
      const height = Math.abs(yStart - yEnd);
      const stacked = direction === 1 ? positiveStacked : negativeStacked;
      // 首段不画分隔；太薄段也不画（段本身保留供守恒/提示）。
      const separatorY = stacked && height >= 1 ? yStart : null;
      segments.push({
        key: item.key,
        value,
        color: item.color,
        isOther: item.isOther === true,
        direction,
        lower,
        upper,
        yStart,
        yEnd,
        height,
        separatorY,
      });
      if (direction === 1) {
        positive = upper;
        positiveStacked = true;
      } else {
        negative = upper;
        negativeStacked = true;
      }
    }
    return {
      x: x[index] ?? 0,
      width,
      left: (x[index] ?? 0) - leftHalf,
      net: positive + negative,
      positiveTop: positive,
      negativeBottom: negative,
      segments,
    };
  });
}
