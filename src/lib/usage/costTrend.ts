// 费用趋势适配纯层（增量 Task 5）：把后端 10^-15 定点金额投影为图形可消费的数值/几何/提示。
//
// 消费方：`UsageCostTrendChart`、`UsageCostCard`（费用卡）与 `tests/usage/v2-cost-trend.test.tsx`。
//
// 纪律（增量设计 §API 等效费用卡 / §费用时序取数）：
//  * 金额沿用 `Estimate.amount_scaled` 的定点 `i128` 十进制串；排序/Other 用 BigInt 精确整数，
//    只有投影 SVG 坐标时才转浮点，不在前端乘汇率、不累加展示后的舍入串；
//  * 缺价 `amount = null` 不当 0（真实免费 `"0"` 独立）；coverageRate=null（分母不可比）
//    仍显示正金额，标「覆盖率未知」，不冒充 0%/100%；
//  * 图按所选币种金额排名，表按 Token 榜，二者各自独立；图例/展开用 `trendGeometry` 的成对色；
//  * `dailyFallback` / `noUsableHours` / `unplaceableTokens` 如实申报，不向任一柱补差；
//  * 不倒改 `groupedTrend.ts` / `groupedTrend.tsx` / `index.css` / locale / query / mock，
//    复用共用纯层 `rankByTotal` / `paletteVarsAt` / `barWidthOf` / `buildBarColumns`。
import {
  OTHER_COLOR_VAR_PAIR,
  TOP_N,
  barWidthOf,
  buildBarColumns,
  paletteAt,
  type BarColumn,
  type ColorPair,
  type TrendSeriesInput,
} from "@/lib/usage/trendGeometry";

import { formatNativeMoney } from "@/lib/usage/displayCurrency";
import { groupDisplayName } from "@/lib/usage/distributionV2";
import type { DistributionGroup } from "@/types/usageV2";
import { fullBucketLabel } from "@/lib/usage/groupedTrend";
import type { DisplayCurrency } from "@/lib/usage/displayCurrency";
import type { TFn } from "@/lib/usage/range";
import type {
  CostStatus,
  CostTrendCurrency,
  CostTrendSeries,
  CostTrendValue,
  UsageCostTrend,
} from "@/types/usageV2";

/** 后端金额 = 10^-15 定点整数（与 Rust `1_000_000_000_000_000` 同口径）。 */
export const COST_SCALE = 1_000_000_000_000_000n;

/** 精确解析后端定点十进制串；非法/空/null → null（缺价不静默当 0）。 */
export function fixedScaled(raw: string | null | undefined): bigint | null {
  if (raw === null || raw === undefined || raw === "") return null;
  if (!/^\d+(?:\.\d+)?$/.test(raw)) return null;
  const [whole, fraction = ""] = raw.split(".");
  const digits = BigInt(`${whole}${fraction}` || "0");
  // 金额 = digits / 10^fraction.length；乘 10^15 得定点整数：digits × 10^(15 - 小数位)。
  if (fraction.length > 15) return null; // 超过定点精度不静默截断
  return digits * 10n ** BigInt(15 - fraction.length);
}

/** 定点整数 → 十进制字符串（完整精度，与 Rust `usd_string` 同义）。 */
export function formatScaledFixed(scaled: bigint): string {
  const whole = scaled / COST_SCALE;
  const fraction = scaled % COST_SCALE;
  const tail = fraction.toString().padStart(15, "0").replace(/0+$/, "");
  return tail === "" ? whole.toString() : `${whole}.${tail}`;
}

/** 取所选币种的后端原生结果（不做前端汇率换算）；USD/CNY 各自 status/coverage/converted 独立。 */
export function currencyOf(value: CostTrendValue, currency: DisplayCurrency): CostTrendCurrency {
  return currency === "cny" ? value.cny : value.usd;
}

/** 单个单元 → 精确整数金额；缺价为 0n（不贡献柱高），真实免费 `"0"` 也是 0n。 */
export function amountScaledOf(value: CostTrendValue, currency: DisplayCurrency): bigint {
  return fixedScaled(currencyOf(value, currency).amount) ?? 0n;
}

/** 多个定点十进制串精确求和（BigInt，无浮点毛刺）。 */
export function aggregatedScaled(
  amounts: readonly (string | null | undefined)[],
  _currency: DisplayCurrency
): bigint {
  return amounts.reduce<bigint>((sum, raw) => sum + (fixedScaled(raw) ?? 0n), 0n);
}

/** 图系列视图：身份 + 排名 + 精确金额 + 色对；只含渲染所需，不含表格证据。 */
export interface CostTrendViewSeries {
  key: string;
  label: string;
  /** 窗口精确金额（BigInt） */
  totalScaled: bigint;
  /** 逐桶精确金额（BigInt，与桶等长同序） */
  scaledValues: bigint[];
  /** 柱面色（按排名成对色） */
  color: string;
  /** 折线色（图例/提示用；所有模式图例取柱色） */
  lineColor: string;
  /** 是否聚合其他层 */
  isOther: boolean;
  /** 结构化身份展示名（`groupDisplayName`，不生渲 wire label） */
  displayName: string;
  /** 完整证据（title），无额外证据为 null */
  fullEvidence: string | null;
  /** 原始后端单元（提示取状态/覆盖/换算） */
  cells: readonly CostTrendValue[];
}

export interface CostTrendNotes {
  dailyFallback: boolean;
  noUsableHours: boolean;
  unplaceableTokens: number;
  provenance: UsageCostTrend["provenance"];
  pricingGranularity: UsageCostTrend["pricingGranularity"];
}

export interface CostSeriesView {
  currency: DisplayCurrency;
  /** 按精确金额降序、同值稳定 key 升序的全量系列 */
  ranked: CostTrendViewSeries[];
  /** 折叠前五（total 视图为空） */
  top: CostTrendViewSeries[];
  /** 第六名及以后逐桶精确累加；组数 ≤ 5 时为 null */
  other: CostTrendViewSeries | null;
  /** total 视图每桶单蓝柱（无系列） */
  totalSeries: CostTrendViewSeries | null;
  /** 窗口全集精确金额 */
  totalScaled: bigint;
  /** 是否有任一正金额（无则空态，不画假零柱） */
  hasData: boolean;
  /** 是否分组视图 */
  grouped: boolean;
  notes: CostTrendNotes;
  trend: UsageCostTrend;
}

/**
 * 折叠「其他」逐桶汇总：金额 = 各尾部组定点金额精确相加（BigInt）；
 * 覆盖/状态/换算只在**全部**成员都有可证分母时才汇总，否则未知，绝不发明「已估价」。
 * 全缺价保持 amount=null（未估价），真实免费 "0" 保持 amount="0"。
 */
function aggregateOtherCells(
  cells: readonly CostTrendValue[],
  currency: DisplayCurrency
): CostTrendValue {
  const relevant = cells.filter((c) => c.hasSamples || currencyOf(c, currency).amount !== null);
  const currencys = relevant.map((c) => currencyOf(c, currency));
  const scaled = currencys.reduce((n, c) => n + (fixedScaled(c.amount) ?? 0n), 0n);
  const allComparable = relevant.length > 0 && currencys.every((c) => c.coverageRate !== null);
  const tokenUsage = relevant.reduce((n, c) => n + c.tokenUsage, 0);
  const pricedTokens = currencys.reduce((n, c) => n + c.pricedTokens, 0);
  const unpricedTokens = currencys.reduce((n, c) => n + c.unpricedTokens, 0);
  const converted = currencys.some((c) => c.converted);
  const coverageRate = allComparable && tokenUsage > 0 ? pricedTokens / tokenUsage : null;
  const anyAmount = currencys.some((c) => c.amount !== null);
  // amount=null ⇒ 缺价（未估价），即便有已估不到的净更正/不可比分母也不冒充「部分估价」；
  // 只有确有已估金额且仍有不可比分母时才标 partial。
  const status: CostStatus = !anyAmount
    ? "unpriced"
    : !allComparable
      ? "partial"
      : scaled === 0n && currencys.every((c) => c.amount === "0")
        ? "priced"
        : pricedTokens >= tokenUsage && tokenUsage > 0
          ? "priced"
          : pricedTokens > 0
            ? "partial"
            : "unpriced";
  const amount =
    relevant.length === 0 || currencys.every((c) => c.amount === null)
      ? null
      : formatScaledFixed(scaled);
  const cell: CostTrendCurrency = {
    amount,
    pricedTokens,
    unpricedTokens,
    coverageRate,
    status,
    converted,
  };
  return {
    hasSamples: relevant.some((c) => c.hasSamples),
    tokenUsage,
    usd: currency === "usd" ? cell : emptyCurrency(),
    cny: currency === "cny" ? cell : emptyCurrency(),
  };
}

function emptyCurrency(): CostTrendCurrency {
  return {
    amount: null,
    pricedTokens: 0,
    unpricedTokens: 0,
    coverageRate: null,
    status: "unpriced",
    converted: false,
  };
}

/** 前端「其他」呈现键（与任何后端组 key 不撞）。 */
export const COST_OTHER_KEY = "usage:cost-other";
/** total 视图单柱 key（不进图例/提示行）。 */
export const COST_TOTAL_KEY = "usage:cost-total";

/**
 * 图内专用金额显示：表格/导出沿用 `formatNativeMoney`（最多 6 位小数），
 * 这里必须让 1e-15 级正额仍可区分——先按后端定点整数判定零/微额，
 * 零显示 `0`，正额按完整精度十进制串保留有效位，再补币种符号。
 */
export function formatChartMoney(raw: string | null, currency: DisplayCurrency): string | null {
  const scaled = fixedScaled(raw);
  if (scaled === null) return null;
  const table = formatNativeMoney(raw, currency);
  if (table === null) return null;
  // 表格格式 >=0.01 两位小数、<0.01 至多六位；只有正额被表格裁成 $0.00 时改用完整精度，
  // 其余沿用表格格式（0.5 → $0.50），不让图与表的常规金额产生无谓差异。
  if (scaled > 0n && table.endsWith("0.00")) {
    const symbol = currency === "cny" ? "¥" : "$";
    return `${symbol}${formatScaledFixed(scaled)}`;
  }
  return table;
}

function colorPairAt(rank: number, count: number): ColorPair {
  return paletteAt(rank, count);
}

/**
 * 费用视图纯层：只按当前币种精确金额排名；折叠 Other 逐桶 BigInt 累加；
 * 展开前后桶键、轴与净额不变。total 视图无系列，构造单蓝柱。
 */
export function costSeriesView(
  series: readonly CostTrendSeries[] | null | undefined,
  currency: DisplayCurrency,
  expanded: boolean,
  isTotal = false,
  trend?: UsageCostTrend,
  t: TFn = (key) => key,
  groupBy: DistributionGroup = "model"
): CostSeriesView {
  const grouped = !isTotal;
  const buckets = trend?.buckets ?? [];
  const notes: CostTrendNotes = {
    dailyFallback: trend?.dailyFallback ?? false,
    noUsableHours: trend?.noUsableHours ?? false,
    unplaceableTokens: trend?.unplaceableTokens ?? 0,
    provenance: trend?.provenance ?? null,
    pricingGranularity: trend?.pricingGranularity ?? "hour",
  };
  const all = (series ?? []).map((s) => ({
    key: s.key,
    label: s.label,
    sourceSeries: s,
    cells: s.values,
    totalScaled: amountScaledOf(s.total, currency),
    scaledValues: s.values.map((v) => amountScaledOf(v, currency)),
  }));
  // 排名：精确金额降序、同值稳定 key 升序；不按译名或逐桶排序。
  const sorted = [...all].sort(
    (a, b) =>
      (b.totalScaled > a.totalScaled ? 1 : b.totalScaled < a.totalScaled ? -1 : 0) ||
      a.key.localeCompare(b.key)
  );
  const ranked: CostTrendViewSeries[] = sorted.map((s, rank) => {
    const pair = colorPairAt(rank, sorted.length);
    // 用结构化身份走共用展示适配：未知/未指定/可能混合走 i18n；模型同名展示渠道不靠解析 key。
    const identity = all.find((x) => x.key === s.key)!;
    const display = groupDisplayName(identity.sourceSeries, groupBy, t);
    return {
      ...s,
      color: pair.bar,
      lineColor: pair.line,
      isOther: false,
      displayName: display.text,
      fullEvidence: display.full,
    };
  });

  let other: CostTrendViewSeries | null = null;
  if (grouped && ranked.length > TOP_N && !expanded) {
    const rest = ranked.slice(TOP_N);
    // 折叠灰段保留逐桶精确金额与可证状态：金额 = 各尾部组定点金额之和（BigInt）；
    // 覆盖/状态/换算只在所有尾部组都有可证分母时汇总，否则标记 unknown，不发明「已估价」。
    const aggregatedCells = buckets.map((_bucket, i) =>
      aggregateOtherCells(
        rest.map((s) => s.cells[i]).filter((c): c is CostTrendValue => Boolean(c)),
        currency
      )
    );
    other = {
      key: COST_OTHER_KEY,
      label: "usage.trend.other",
      totalScaled: rest.reduce((n, s) => n + s.totalScaled, 0n),
      scaledValues: buckets.map((_b, i) =>
        rest.reduce((n, s) => n + (s.scaledValues[i] ?? 0n), 0n)
      ),
      color: OTHER_COLOR_VAR_PAIR.bar,
      lineColor: OTHER_COLOR_VAR_PAIR.line,
      isOther: true,
      displayName: "usage.trend.other",
      fullEvidence: null,
      cells: aggregatedCells,
    };
  }

  const totalScaled = trend
    ? amountScaledOf(trend.total, currency)
    : ranked.reduce((n, s) => n + s.totalScaled, 0n);
  // 真实免费窗（amount='0'、有样本）也有可画零桶与可交互提示，不当作无数据；
  // 只有当前币种连一个已估金额都没有才隐藏图。
  const hasData = trend
    ? currencyOf(trend.total, currency).amount !== null ||
      buckets.some((b) => currencyOf(b.total, currency).amount !== null)
    : ranked.some((s) => s.cells.some((c) => currencyOf(c, currency).amount !== null));

  let totalSeries: CostTrendViewSeries | null = null;
  if (isTotal) {
    totalSeries = {
      key: COST_TOTAL_KEY,
      label: "usage.cost.trend.totalBar",
      totalScaled,
      scaledValues: buckets.map((b) => amountScaledOf(b.total, currency)),
      color: "var(--primary)",
      lineColor: "var(--primary)",
      isOther: false,
      displayName: "usage.cost.trend.totalBar",
      fullEvidence: null,
      cells: buckets.map((b) => b.total),
    };
  }

  return {
    currency,
    ranked,
    top: grouped ? ranked.slice(0, TOP_N) : [],
    other,
    totalSeries,
    totalScaled,
    hasData,
    grouped,
    notes,
    trend: trend ?? {
      view: "model",
      granularity: "hour",
      pricingGranularity: "hour",
      provenance: null,
      state: "hasSamples",
      buckets,
      series: [...(series ?? [])],
      total: {
        hasSamples: hasData,
        tokenUsage: 0,
        usd: {
          amount: null,
          pricedTokens: 0,
          unpricedTokens: 0,
          coverageRate: null,
          status: "unpriced",
          converted: false,
        },
        cny: {
          amount: null,
          pricedTokens: 0,
          unpricedTokens: 0,
          coverageRate: null,
          status: "unpriced",
          converted: false,
        },
      },
      noUsableHours: false,
      unplaceableTokens: 0,
      dailyFallback: false,
      pricing: {
        enabled: true,
        snapshotId: null,
        fetchedAt: null,
        stale: false,
        refreshing: false,
        lastError: null,
        fxRate: null,
        fxFetchedAt: null,
        fxSource: null,
        fxFallback: false,
      },
      fxRate: null,
      fxFetchedAt: null,
      fxSource: null,
      fxFallback: false,
    },
  };
}

// ── 布局与柱几何 ───────────────────────────────────────────────────────

export interface CostTrendLayout {
  width: number;
  height: number;
  innerLeft: number;
  innerRight: number;
  innerTop: number;
  innerBottom: number;
  /** 等宽槽中心，与命中区/光标同中心 */
  x: number[];
  y: (value: number) => number;
  /** 当前币种真金额上限（轴按真金额定标，不用展示串） */
  axis: { min: number; max: number; step: number; values: number[] };
  baseY: number;
  barWidth: number;
  labelIndexes: number[];
}

const COST_VIEW_W = 880;
const COST_VIEW_H = 175;
const COST_PAD = { l: 58, r: 20, t: 10, b: 23 } as const;
const AXIS_STEPS = [1, 2, 2.5, 5, 10] as const;

/** 后端定点最小单位 = 10^-15；轴步长小于它只会造重复刻度。 */
const COST_MIN_STEP = 1 / Number(COST_SCALE);

function niceStep(raw: number): number {
  if (!Number.isFinite(raw) || raw <= 0) return 1;
  const base = 10 ** Math.floor(Math.log10(raw));
  const step = (AXIS_STEPS.find((n) => n * base >= raw) ?? 10) * base;
  return Math.max(COST_MIN_STEP, step);
}

/** 真金额轴（当前币种），按逐桶峰值向外圆整；无金额时给 [0,1] 不画假柱。 */
function axisFor(values: readonly number[]): CostTrendLayout["axis"] {
  const finite = values.filter((v) => Number.isFinite(v));
  const peak = Math.max(0, ...finite);
  if (peak <= 0) return { min: 0, max: 1, step: 1, values: [0, 1] };
  const step = niceStep((peak * 1.04) / 4);
  // 小额（如 1e-15）用 niceStep 得极小刻度，浮点累加会丢；按 4 等分取精确刻度，
  // 保证 tick 文案不全是 0。step 只在展示文案格式化，不参与柱高定标。
  const max = Math.ceil((peak * 1.02) / step) * step;
  const out: number[] = [];
  for (let value = 0; value <= max + step / 2; value += step) out.push(value);
  return { min: 0, max, step, values: out };
}

/**
 * 费用图布局：等宽槽中心（首末各半槽），柱宽复用共用纯层，轴按当前币种真金额。
 * `expanded` 只影响入柱系列，不改桶位/轴（全量边界由所有系列给出）。
 */
export function buildCostTrendLayout(
  view: CostSeriesView,
  _currency: DisplayCurrency,
  _expanded: boolean
): CostTrendLayout {
  const buckets = view.trend.buckets;
  const n = buckets.length;
  const innerLeft = COST_PAD.l;
  const innerRight = COST_VIEW_W - COST_PAD.r;
  const innerTop = COST_PAD.t;
  const innerBottom = COST_VIEW_H - COST_PAD.b;
  const spacing = n > 0 ? (innerRight - innerLeft) / n : 0;
  const x = n > 0 ? Array.from({ length: n }, (_, i) => innerLeft + spacing * (i + 0.5)) : [];
  const barWidth = barWidthOf(spacing, n, { left: spacing / 2, right: spacing / 2 });
  // 轴取全量真金额，不随折叠/展开变；total 视图 wire series=[]，必须从 buckets[].total
  // 当前币种精确值取峰值（否则 ranked=[] ⇒ 轴退化为 0–1，真实估价柱 y 越界）。
  const totals = view.grouped
    ? buckets.map((_b, i) => view.ranked.reduce((n, s) => n + (s.scaledValues[i] ?? 0n), 0n))
    : buckets.map((b) => amountScaledOf(b.total, view.currency));
  const peak = Number(formatScaledFixed(totals.reduce((a, b) => (a > b ? a : b), 0n)));
  const axis = axisFor([peak]);
  const y = (value: number): number => innerBottom - (value / axis.max) * (innerBottom - innerTop);
  const step = n >= 29 ? 4 : n > 12 ? 2 : 1;
  const labelIndexes = x.map((_x, i) => i).filter((i) => i % step === 0 || i === n - 1);
  return {
    width: COST_VIEW_W,
    height: COST_VIEW_H,
    innerLeft,
    innerRight,
    innerTop,
    innerBottom,
    x,
    y,
    axis,
    baseY: innerBottom,
    barWidth,
    labelIndexes,
  };
}

/** 生成共用柱基元的入参（BigInt → number 只在投影坐标时发生）。 */
export function costSeriesInputs(view: CostSeriesView, expanded: boolean): TrendSeriesInput[] {
  const shown = view.grouped
    ? [...view.top, ...(view.other ? [view.other] : [])]
    : view.totalSeries
      ? [view.totalSeries]
      : [];
  if (expanded && view.grouped) shown.splice(0, shown.length, ...view.ranked);
  return shown.map((s) => ({
    key: s.key,
    values: s.scaledValues.map((v) => Number(formatScaledFixed(v))),
    color: s.color,
    isOther: s.isOther,
  }));
}

/** 每桶柱（正段向上；费用无负净额，仍走共用几何保证细白分隔与等宽槽）。 */
export function buildCostTrendColumns(
  layout: CostTrendLayout,
  view: CostSeriesView,
  _currency: DisplayCurrency,
  expanded: boolean
): BarColumn[] {
  if (view.trend.buckets.length === 0) return [];
  return buildBarColumns({
    series: costSeriesInputs(view, expanded),
    bucketCount: view.trend.buckets.length,
    x: layout.x,
    width: layout.barWidth,
    y: layout.y,
  });
}

// ── 提示 ───────────────────────────────────────────────────────────────

export interface CostTipRow {
  key: string;
  label: string;
  /** 已格式化的当前币种金额（含符号） */
  amount: string;
  /** 原始 coverageRate；null = 分母不可比，不当 0/100% */
  coverage: number | null;
  coverageText: string;
  status: string;
  converted: boolean;
  color: string;
  /** 结构化身份完整证据（显示名之外的原始 provider 等） */
  fullEvidence: string | null;
}

export interface CostTipMeta {
  /** 本桶本币后端原状态文案（不造值） */
  status: string;
  /** 本桶本币覆盖率文案；null 分母不可比 → 覆盖率未知 */
  coverageText: string;
  /** 本桶本币是否含换算分量 */
  converted: boolean;
}

export interface CostTip {
  fullLabel: string;
  /** 桶总估价（当前币种展示） */
  total: string;
  /** 桶级本币元数据（状态/覆盖/换算）；无记录空桶为 null，不造值 */
  meta: CostTipMeta | null;
  rows: CostTipRow[];
  /** 需要申报的额外文案 i18n 键（由组件 t() 翻译） */
  noteKeys: string[];
  /** 已翻译的申报文案（含 {{n}} 等插值，组件直接渲染） */
  noteTexts: string[];
}

/** 覆盖率文案：99.96% 这类不能上取整成 100%；仅恰好 0/1 显示整数。 */
function coverageTextOf(coverage: number | null, t: TFn): string {
  return coverage === null
    ? t("usage.cost.trend.coverageUnknown")
    : t("usage.cost.trend.coverageValue", {
        v: `${coverage === 0 || coverage === 1 ? Math.round(coverage * 100) : (Math.floor(coverage * 10000) / 100).toFixed(2).replace(/\.?0+$/, "")}%`,
      });
}

/**
 * 桶级本币元数据：只取该桶当前币种后端的原 status/coverage/converted，
 * 无记录空桶（无样本且无已估金额）不造值返回 null；不含金额，避免与标题重复。
 */
function bucketMetaOf(
  bucket: CostTrendValue,
  currency: DisplayCurrency,
  t: TFn
): CostTipMeta | null {
  const cell = currencyOf(bucket, currency);
  if (!bucket.hasSamples && cell.amount === null) return null;
  const coverage =
    cell.coverageRate === null
      ? null
      : Number.isFinite(cell.coverageRate)
        ? cell.coverageRate
        : null;
  return {
    status: t(`usage.cost.statusValue.${cell.status}`),
    coverageText: coverageTextOf(coverage, t),
    converted: cell.converted,
  };
}

/**
 * 同桶提示：金额取当前币种后端已算值，覆盖/状态/换算随币种；
 * coverageRate=null 明说「覆盖率未知」，不冒充 0%/100%；额外申报 dailyFallback /
 * noUsableHours / unplaceableTokens（不补柱）。
 */
export function costTooltip(
  view: CostSeriesView,
  index: number,
  expanded: boolean,
  currency: DisplayCurrency,
  t: TFn
): CostTip {
  const bucket = view.trend.buckets[index];
  if (!bucket)
    return { fullLabel: "", total: "", meta: null, rows: [], noteKeys: [], noteTexts: [] };
  const totalCell = currencyOf(bucket.total, currency);
  // 精确区分「无记录 / 实际缺价 / 真实零」：无样本且无已估金额是本桶无记录，
  // 不冒充未估价；有样本但无已估金额才是缺价；有已估金额才显示金额（即使为 0）。
  const total =
    !bucket.total.hasSamples && totalCell.amount === null
      ? t("usage.cost.trend.tipNoRecords")
      : (formatChartMoney(totalCell.amount, currency) ?? t("usage.cost.unpriced"));
  const shown = view.grouped
    ? expanded
      ? view.ranked
      : [...view.top, ...(view.other ? [view.other] : [])]
    : [];
  const rows: CostTipRow[] = shown.flatMap((s) => {
    const cell = s.cells[index];
    if (!cell) return [];
    // 无样本且缺价的空位不造条目；真实免费 "0" 仍列出。
    if (!cell.hasSamples && currencyOf(cell, currency).amount === null) return [];
    const c = currencyOf(cell, currency);
    const coverage =
      c.coverageRate === null ? null : Number.isFinite(c.coverageRate) ? c.coverageRate : null;
    return [
      {
        key: s.key,
        label: s.isOther ? t("usage.trend.other") : s.displayName,
        amount: formatChartMoney(c.amount, currency) ?? t("usage.cost.unpriced"),
        coverage,
        coverageText: coverageTextOf(coverage, t),
        status: t(`usage.cost.statusValue.${c.status}`),
        converted: c.converted,
        color: s.color,
        fullEvidence: s.fullEvidence,
      },
    ];
  });
  const noteKeys: string[] = [];
  const noteTexts: string[] = [];
  if (view.notes.dailyFallback) {
    noteKeys.push("usage.cost.reason.timePriceDailyFallback");
    noteTexts.push(t("usage.cost.reason.timePriceDailyFallback"));
  }
  if (view.notes.noUsableHours) {
    noteKeys.push("usage.cost.trend.noUsableHours");
    noteTexts.push(t("usage.cost.trend.noUsableHours"));
  }
  if (view.notes.unplaceableTokens > 0) {
    noteKeys.push("usage.cost.trend.unplaceable");
    noteTexts.push(
      t("usage.cost.trend.unplaceable", {
        n: view.notes.unplaceableTokens.toLocaleString(),
      })
    );
  }
  return {
    fullLabel: fullBucketLabel(bucket.key, view.trend.granularity),
    total,
    meta: bucketMetaOf(bucket.total, currency, t),
    rows,
    noteKeys,
    noteTexts,
  };
}

/** 图口径说明（卡头第二行）：当前币种 + 柱高含义 + 如实申报的降级/缺口。 */
export function costTrendDescription(view: CostSeriesView, t: TFn): string {
  const currency = view.currency === "cny" ? "CNY" : "USD";
  const base = t("usage.cost.trend.desc", { currency });
  const parts = [base];
  if (view.notes.dailyFallback) parts.push(t("usage.cost.trend.dailyFallback"));
  if (view.notes.noUsableHours) parts.push(t("usage.cost.trend.noUsableHours"));
  if (view.notes.unplaceableTokens > 0) {
    parts.push(
      t("usage.cost.trend.unplaceableShort", { n: view.notes.unplaceableTokens.toLocaleString() })
    );
  }
  return parts.join(" · ");
}
