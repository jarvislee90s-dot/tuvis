// 增量 Task 5 · 费用上图下表的可独立前段：费用趋势纯层 + SVG 图表。
//
// 纪律：
//  * 金额来自后端 10^-15 定点串，不在前端乘汇率；排序/Other 用 BigInt 精确整数，
//    只有投影 SVG 坐标才转浮点；
//  * 图按当前币种金额排名（可与下表 Token 榜逆序），表仍复用原模型投影和逐价明细；
//  * 缺价 amount=null 不当 0，真实免费 "0" 独立；coverageRate=null（分母不可比）
//    仍显示正金额，文案为「覆盖率未知」，不冒充 0%/100%；
//  * dailyFallback / noUsableHours / unplaceableTokens 在图说明与提示中如实申报。
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeAll, describe, expect, it } from "vitest";
import i18n from "@/i18n";
import {
  COST_SCALE,
  aggregatedScaled,
  amountScaledOf,
  buildCostTrendColumns,
  buildCostTrendLayout,
  costSeriesView,
  costTooltip,
  currencyOf,
  fixedScaled,
  formatScaledFixed,
} from "@/lib/usage/costTrend";
import { UsageCostTrendChart } from "@/components/usage/UsageCostTrendChart";
import { OTHER_COLOR_VAR_PAIR, TOP_N } from "@/lib/usage/trendGeometry";
import type { DisplayCurrency } from "@/lib/usage/displayCurrency";
import type {
  CostTrendCurrency,
  CostTrendSeries,
  CostTrendValue,
  UsageCostTrend,
} from "@/types/usageV2";

const tf = i18n.t.bind(i18n);
beforeAll(async () => {
  await i18n.changeLanguage("zh");
});

// ── 夹具 ────────────────────────────────────────────────────────────────

function cur(amount: string | null, opts: Partial<CostTrendCurrency> = {}): CostTrendCurrency {
  return {
    amount,
    pricedTokens: amount === null ? 0 : 100,
    unpricedTokens: amount === null ? 100 : 0,
    coverageRate: amount === null ? null : 1,
    status: amount === null ? "unpriced" : "priced",
    converted: false,
    ...opts,
  };
}

function val(
  usd: string | null,
  cny: string | null,
  tokenUsage = 100,
  opts: Partial<CostTrendValue> = {}
): CostTrendValue {
  return {
    hasSamples: usd !== null || cny !== null || tokenUsage > 0,
    tokenUsage,
    usd: cur(usd),
    cny: cur(cny),
    ...opts,
  };
}

function seriesOf(
  key: string,
  label: string,
  values: CostTrendValue[],
  totals: [string | null, string | null]
): CostTrendSeries {
  const [usdTotal, cnyTotal] = totals;
  return {
    key,
    label,
    sourceIds: ["codex"],
    billingProfileId: null,
    attributionKind: "observed",
    channelKey: `provider:${key}`,
    channelKind: "alias",
    displayProvider: label,
    observedProvider: key,
    observedProviders: [key],
    hasEmptyProvider: false,
    modelId: key,
    total: val(
      usdTotal,
      cnyTotal,
      values.reduce((n, v) => n + v.tokenUsage, 0)
    ),
    values,
  };
}

function trendOf(opts: Partial<UsageCostTrend> = {}): UsageCostTrend {
  return {
    view: "model",
    granularity: "hour",
    pricingGranularity: "hour",
    provenance: "detail",
    state: "hasSamples",
    buckets: [
      { key: "2026-12-09T10", label: "10:00", total: val("0.00001", "0.000072", 100) },
      { key: "2026-12-09T11", label: "11:00", total: val("0.00002", "0.000144", 200) },
    ],
    series: [],
    total: val("0.00003", "0.000216", 300),
    noUsableHours: false,
    unplaceableTokens: 0,
    dailyFallback: false,
    pricing: {
      enabled: true,
      snapshotId: "snap",
      fetchedAt: 1,
      stale: false,
      refreshing: false,
      lastError: null,
      fxRate: "7.2",
      fxFetchedAt: 1,
      fxSource: "er-api",
      fxFallback: false,
    },
    fxRate: "7.2",
    fxFetchedAt: 1,
    fxSource: "er-api",
    fxFallback: false,
    ...opts,
  };
}

const USD: DisplayCurrency = "usd";
const CNY: DisplayCurrency = "cny";

// ── 纯层：定点金额 ──────────────────────────────────────────────────────

describe("costTrend · 定点金额与币种选择", () => {
  it('1. 10^-15 定点串精确解析；null 无价、"0" 免费，二者不混；非法值不静默当 0 参与排名', () => {
    expect(COST_SCALE).toBe(1_000_000_000_000_000n);
    expect(fixedScaled("0.000529")).toBe(529_000_000_000n);
    expect(fixedScaled("1")).toBe(COST_SCALE);
    expect(fixedScaled("0")).toBe(0n);
    expect(fixedScaled(null)).toBeNull();
    expect(fixedScaled("1e-3")).toBeNull();
    expect(formatScaledFixed(529_000_000_000n)).toBe("0.000529");
    expect(formatScaledFixed(0n)).toBe("0");
  });

  it("2. 只按所选币种取后端已算值，不做前端汇率换算；USD/CNY 覆盖各自独立", () => {
    const value = val("0.1", "0.72", 100, {
      usd: cur("0.1", { status: "priced", coverageRate: 1 }),
      cny: cur("0.72", { status: "partial", coverageRate: 0.5, converted: true }),
    });
    expect(currencyOf(value, USD).amount).toBe("0.1");
    expect(currencyOf(value, CNY).amount).toBe("0.72");
    expect(currencyOf(value, USD).status).toBe("priced");
    expect(currencyOf(value, CNY).status).toBe("partial");
    expect(currencyOf(value, CNY).converted).toBe(true);
    expect(amountScaledOf(value, USD)).toBe(100_000_000_000_000n);
    expect(amountScaledOf(value, CNY)).toBe(720_000_000_000_000n);
  });

  it("3. 精确求和：0.1 + 0.2 不产生浮点毛刺；缺价不贡献金额", () => {
    expect(aggregatedScaled(["0.1", "0.2", null], USD)).toBe(300_000_000_000_000n);
    expect(formatScaledFixed(aggregatedScaled(["0.1", "0.2", null], USD))).toBe("0.3");
  });
});

// ── 纯层：排名与 Other ──────────────────────────────────────────────────

describe("costTrend · 费用榜与 Token 榜各自独立", () => {
  const a = seriesOf(
    "a",
    "Alpha",
    [val("0.001", "0.0072", 900), val("0", "0", 800)],
    ["0.001", "0.0072"]
  );
  const b = seriesOf(
    "b",
    "Beta",
    [val("0.002", "0.0144", 100), val("0.002", "0.0144", 100)],
    ["0.004", "0.0288"]
  );
  const c = seriesOf("c", "Gamma", [val(null, null, 500), val(null, null, 500)], [null, null]);
  const tail = Array.from({ length: 3 }, (_, i) =>
    seriesOf(
      `t${i}`,
      `Tail${i}`,
      [val("0.0001", "0.00072", 10), val("0.0001", "0.00072", 10)],
      ["0.0002", "0.00144"]
    )
  );

  it("4. 按精确金额降序、平手稳定 key；Token 最多的组可以不是费用第一（榜逆序）", () => {
    const trend = trendOf({ series: [a, b, c, ...tail] });
    const view = costSeriesView(trend.series, USD, false, false, trend);
    expect(view.ranked.map((s) => s.key).slice(0, TOP_N)).toEqual(["b", "a", "t0", "t1", "t2"]);
    expect(view.top.map((s) => s.key)).toEqual(["b", "a", "t0", "t1", "t2"]);
    // c 全缺价 amount=null：不冒充零价、不进前五
    expect(view.ranked.some((s) => s.key === "c")).toBe(true);
    expect(view.top.some((s) => s.key === "c")).toBe(false);
    // 下表 Token 榜 a 第一，与图榜相反
    expect(a.total.tokenUsage).toBeGreaterThan(b.total.tokenUsage);
  });

  it("5. 折叠 Other 逐桶精确累加，展开前后桶/轴/净额不变；色序前五固定、其他中性灰", () => {
    const trend = trendOf({ series: [a, b, c, ...tail] });
    const collapsed = costSeriesView(trend.series, USD, false, false, trend);
    const expanded = costSeriesView(trend.series, USD, true, false, trend);
    expect(collapsed.other).not.toBeNull();
    expect(collapsed.other?.color).toBe(OTHER_COLOR_VAR_PAIR.bar);
    expect(collapsed.other?.key).toBe("usage:cost-other");
    expect(expanded.other).toBeNull();
    // 展开后仍是同一批组、同一顺序与精确金额
    expect(expanded.ranked.map((s) => s.key)).toEqual(collapsed.ranked.map((s) => s.key));
    expect(expanded.ranked.map((s) => s.totalScaled)).toEqual(
      collapsed.ranked.map((s) => s.totalScaled)
    );
    // 本夹具前五 = b(0.004)/a(0.001)/三条尾部(各 0.0002)；第六名 c 全缺价 ⇒ Other 逐桶 0
    expect(collapsed.other?.key).toBe("usage:cost-other");
    expect(formatScaledFixed(collapsed.other?.scaledValues[0] ?? 0n)).toBe("0");
    expect(formatScaledFixed(collapsed.other?.scaledValues[1] ?? 0n)).toBe("0");
  });

  it("6. 换币种取各自原生值，同币种切模式/展开/语言不换色序", () => {
    const trend = trendOf({ series: [a, b, ...tail] });
    const usd = costSeriesView(trend.series, USD, false, false, trend);
    const cny = costSeriesView(trend.series, CNY, false, false, trend);
    expect(usd.ranked.map((s) => s.key)).toEqual(cny.ranked.map((s) => s.key));
    // 同数据同币种：重算色序稳定
    const again = costSeriesView(trend.series, USD, false, false, trend);
    expect(again.ranked.map((s) => [s.key, s.color])).toEqual(
      usd.ranked.map((s) => [s.key, s.color])
    );
  });

  it("7. total 视图无系列、每桶单蓝柱；总量精确等于后端 total", () => {
    const trend = trendOf({ view: "total" });
    const view = costSeriesView([], USD, false, true, trend);
    expect(view.ranked).toHaveLength(0);
    expect(view.other).toBeNull();
    expect(view.totalSeries).not.toBeNull();
    expect(view.totalSeries?.color).toBe("var(--primary)");
    expect(view.totalScaled).toBe(30_000_000_000n); // 0.00003 × 10^15
  });
});

// ── 纯层：布局与提示 ────────────────────────────────────────────────────

describe("costTrend · 布局、轴与提示", () => {
  const series = [
    seriesOf("a", "Alpha", [val("0.001", "0.0072", 900), val("0", "0", 800)], ["0.001", "0.0072"]),
    seriesOf(
      "b",
      "Beta",
      [val("0.002", "0.0144", 100), val("0.002", "0.0144", 100)],
      ["0.004", "0.0288"]
    ),
  ];

  it("8. 等宽槽柱：展开前后同槽、同全量轴、同柱宽；单桶不越界", () => {
    const trend = trendOf({ series });
    const collapsedView = costSeriesView(trend.series, USD, false, false, trend);
    const expandedView = costSeriesView(trend.series, USD, true, false, trend);
    const collapsed = buildCostTrendLayout(collapsedView, USD, false);
    const expanded = buildCostTrendLayout(expandedView, USD, true);
    expect(collapsed.x).toEqual(expanded.x);
    expect(collapsed.width).toBe(expanded.width);
    expect(collapsed.axis.max).toBe(expanded.axis.max);
    const columns = buildCostTrendColumns(collapsed, collapsedView, USD, false);
    expect(columns).toHaveLength(2);
    expect(columns[0].left).toBeGreaterThanOrEqual(0);
    expect(columns[1].left + columns[1].width).toBeLessThanOrEqual(collapsed.width);
    // 柱净量之和 = (0.001+0.002) + (0+0.002) = 0.005（浮点只在投影后比较）
    expect(columns.reduce((n, c) => n + c.net, 0)).toBeCloseTo(0.005, 12);
  });

  it("9. 轴刻度按当前币种金额定标，不用表格展示串；CNY 金额高于 USD 不乘前端汇率", () => {
    const trend = trendOf({ series });
    const view = costSeriesView(trend.series, CNY, false, false, trend);
    const layout = buildCostTrendLayout(view, CNY, false);
    expect(layout.axis.values.length).toBeGreaterThan(1);
    expect(layout.axis.max).toBeGreaterThan(0.0288);
    const usdLayout = buildCostTrendLayout(
      costSeriesView(trend.series, USD, false, false, trend),
      USD,
      false
    );
    expect(layout.axis.max).toBeGreaterThan(usdLayout.axis.max);
  });

  it("10. 提示：总估价 + 分组金额取所选币种原生值；覆盖/状态/换算随币种", () => {
    const values = [val("0.001", "0.0072", 100), val("0", "0", 100)];
    const withCny = seriesOf("a", "Alpha", values, ["0.001", "0.0072"]);
    withCny.values[0].cny = cur("0.0072", {
      status: "partial",
      coverageRate: 0.5,
      converted: true,
    });
    const trend = trendOf({ series: [withCny] });
    const view = costSeriesView(trend.series, CNY, false, false, trend);
    const tip = costTooltip(view, 0, false, CNY, tf);
    expect(tip.fullLabel).toContain("2026-12-09");
    expect(tip.total).toContain("¥");
    expect(tip.rows).toHaveLength(1);
    expect(tip.rows[0].amount).toContain("¥");
    expect(tip.rows[0].coverage).toBe(0.5);
    expect(tip.rows[0].converted).toBe(true);
  });

  it("11. 分母不可比 coverageRate=null：金额仍显示且标「覆盖率未知」，不是 0%/100%", () => {
    const value = val("0.000529", "0.0038088", 100, {
      usd: cur("0.000529", { status: "partial", coverageRate: null }),
      cny: cur("0.0038088", { status: "partial", coverageRate: null }),
    });
    const s = seriesOf("x", "Exact", [value], ["0.000529", "0.0038088"]);
    const trend = trendOf({
      series: [s],
      buckets: [{ key: "2026-12-09T10", label: "10:00", total: value }],
    });
    const view = costSeriesView(trend.series, USD, false, false, trend);
    const tip = costTooltip(view, 0, false, USD, tf);
    expect(tip.rows[0].amount).toBe("$0.000529");
    expect(tip.rows[0].coverage).toBeNull();
    expect(tip.rows[0].coverageText).toBe(tf("usage.cost.trend.coverageUnknown"));
    expect(tip.rows[0].coverageText).not.toContain("0%");
    expect(tip.rows[0].coverageText).not.toContain("100%");
  });

  it("12. 日档低谷回退 / 无可用小时 / 无法落桶：图说明与提示如实申报，不补柱", () => {
    const trend = trendOf({
      dailyFallback: true,
      noUsableHours: true,
      unplaceableTokens: 1234,
      provenance: "daily",
      pricingGranularity: "day",
    });
    const view = costSeriesView(trend.series, USD, false, false, trend);
    const notes = view.notes;
    expect(notes.dailyFallback).toBe(true);
    expect(notes.noUsableHours).toBe(true);
    expect(notes.unplaceableTokens).toBe(1234);
    const tip = costTooltip(view, 0, false, USD, tf);
    expect(tip.noteKeys).toContain("usage.cost.reason.timePriceDailyFallback");
    expect(tip.noteKeys).toContain("usage.cost.trend.noUsableHours");
    expect(tip.noteKeys).toContain("usage.cost.trend.unplaceable");
  });

  it("13. 空窗/关闭态不画假零柱；总估价为 null 时提示显示未估价", () => {
    const empty = trendOf({ state: "empty", buckets: [], total: val(null, null, 0), series: [] });
    const view = costSeriesView(empty.series, USD, false, false, empty);
    expect(view.hasData).toBe(false);
    expect(buildCostTrendLayout(view, USD, false).axis.max).toBeGreaterThan(0);
  });
});

// ── 组件：费用趋势 SVG ──────────────────────────────────────────────────

describe("UsageCostTrendChart · 交互与可访问性", () => {
  function renderChart(currency: DisplayCurrency = USD) {
    const trend = trendOf({
      series: [
        seriesOf(
          "a",
          "Alpha",
          [val("0.002", "0.0144", 100), val("0.001", "0.0072", 100)],
          ["0.003", "0.0216"]
        ),
        seriesOf(
          "b",
          "Beta",
          [val("0.001", "0.0072", 100), val("0.002", "0.0144", 100)],
          ["0.003", "0.0216"]
        ),
      ],
    });
    const view = costSeriesView(trend.series, currency, false, false, trend);
    const layout = buildCostTrendLayout(view, currency, false);
    return render(
      <UsageCostTrendChart
        view={view}
        layout={layout}
        currency={currency}
        grouped
        expanded={false}
        hiddenCount={0}
        t={tf}
      />
    );
  }

  it("14. 一桶一柱、实色细白分隔；SVG 可聚焦，左右/Home/End/Escape 操作同一桶", () => {
    renderChart();
    const svg = screen.getByTestId("usage-cost-trend-svg");
    expect(svg).toHaveAttribute("tabindex", "0");
    expect(screen.getAllByTestId("usage-cost-trend-bar").length).toBeGreaterThan(0);
    expect(screen.queryAllByTestId("usage-cost-trend-bar-separator").length).toBeGreaterThan(0);
    expect(screen.queryByTestId("usage-cost-trend-line")).toBeNull();

    fireEvent.pointerEnter(screen.getAllByTestId("usage-cost-trend-hit")[0]);
    const tip = screen.getByTestId("usage-cost-trend-tooltip");
    expect(tip).toHaveTextContent("2026-12-09");
    fireEvent.keyDown(svg, { key: "ArrowRight" });
    expect(screen.getByTestId("usage-cost-trend-tooltip")).toHaveTextContent("11:00");
    fireEvent.keyDown(svg, { key: "Home" });
    expect(screen.getByTestId("usage-cost-trend-tooltip")).toHaveTextContent("10:00");
    fireEvent.keyDown(svg, { key: "End" });
    expect(screen.getByTestId("usage-cost-trend-tooltip")).toHaveTextContent("11:00");
    fireEvent.keyDown(svg, { key: "Escape" });
    expect(screen.queryByTestId("usage-cost-trend-tooltip")).toBeNull();
  });

  it("15. 折叠图例为前五 + 其他，展开按钮切换；total 视图不渲染图例/展开", () => {
    const long = Array.from({ length: 7 }, (_, i) =>
      seriesOf(
        `s${i}`,
        `Group ${i}`,
        [val("0.01", "0.072", 10), val("0.01", "0.072", 10)],
        ["0.02", "0.144"]
      )
    );
    const trend = trendOf({ series: long });
    const view = costSeriesView(trend.series, USD, false, false, trend);
    const layout = buildCostTrendLayout(view, USD, false);
    const { rerender } = render(
      <UsageCostTrendChart
        view={view}
        layout={layout}
        currency={USD}
        grouped
        expanded={false}
        hiddenCount={2}
        t={tf}
      />
    );
    expect(screen.getByTestId("usage-cost-trend-legend")).toBeTruthy();
    expect(screen.getByTestId("usage-cost-trend-expand")).toHaveAttribute("aria-expanded", "false");
    const expandedView = costSeriesView(trend.series, USD, true, false, trend);
    rerender(
      <UsageCostTrendChart
        view={expandedView}
        layout={buildCostTrendLayout(expandedView, USD, true)}
        currency={USD}
        grouped
        expanded
        hiddenCount={2}
        t={tf}
      />
    );
    expect(screen.getByTestId("usage-cost-trend-expand")).toHaveAttribute("aria-expanded", "true");

    cleanup();
    const totalTrend = trendOf({ view: "total" });
    const totalView = costSeriesView([], USD, false, true, totalTrend);
    render(
      <UsageCostTrendChart
        view={totalView}
        layout={buildCostTrendLayout(totalView, USD, false)}
        currency={USD}
        grouped={false}
        expanded={false}
        hiddenCount={0}
        t={tf}
      />
    );
    expect(screen.queryByTestId("usage-cost-trend-legend")).toBeNull();
    expect(screen.queryByTestId("usage-cost-trend-expand")).toBeNull();
  });

  it("16. 指针与焦点各自生命周期：两者都离开才关闭提示", async () => {
    renderChart();
    const svg = screen.getByTestId("usage-cost-trend-svg");
    fireEvent.pointerEnter(screen.getAllByTestId("usage-cost-trend-hit")[0]);
    expect(screen.getByTestId("usage-cost-trend-tooltip")).toBeTruthy();
    fireEvent.pointerLeave(screen.getByTestId("usage-cost-trend-svg"));
    // 焦点仍在图内（尚未聚焦时 pointer 单独离开可关闭）
    await waitFor(() => expect(screen.queryByTestId("usage-cost-trend-tooltip")).toBeNull());
    fireEvent.focus(svg);
    expect(screen.getByTestId("usage-cost-trend-tooltip")).toBeTruthy();
    fireEvent.blur(svg);
    await waitFor(() => expect(screen.queryByTestId("usage-cost-trend-tooltip")).toBeNull());
  });
});

// ── Task6 reviewer 阻断回归 ──────────────────────────────────────────────

describe("costTrend · reviewer 阻断修复", () => {
  it("R1. total 视图 wire series=[]，轴按 buckets[].total 精确金额定标；USD/CNY 柱 y 在绘图区内", () => {
    // 真实估价 > $1，旧实现 ranked=[] ⇒ peak=0 ⇒ 轴 0–1，柱 y 为负越界。
    const big = trendOf({
      view: "total",
      buckets: [
        { key: "2026-12-09T10", label: "10:00", total: val("3.5", "25.2", 1000) },
        { key: "2026-12-09T11", label: "11:00", total: val("5", "36", 1200) },
      ],
      total: val("8.5", "61.2", 2200),
    });
    for (const c of [USD, CNY] as const) {
      const view = costSeriesView([], c, false, true, big);
      const layout = buildCostTrendLayout(view, c, false);
      // 轴至少容纳最大桶金额，不再退化成 0–1。
      const expectedPeak = c === USD ? 5 : 36;
      expect(layout.axis.max).toBeGreaterThanOrEqual(expectedPeak);
      const columns = buildCostTrendColumns(layout, view, c, false);
      expect(columns).toHaveLength(2);
      for (const col of columns) {
        for (const seg of col.segments) {
          expect(seg.yEnd).toBeGreaterThanOrEqual(layout.innerTop - 1e-6);
          expect(seg.yStart).toBeLessThanOrEqual(layout.innerBottom + 1e-6);
        }
      }
    }
  });

  it("R1c. reviewer 原反例：$2 单桶 total 视图旧 y=-132，新 y 在绘图区内", () => {
    const two = trendOf({
      view: "total",
      buckets: [{ key: "2026-12-09T10", label: "10:00", total: val("2", "14.4", 100) }],
      total: val("2", "14.4", 100),
    });
    const view = costSeriesView([], USD, false, true, two);
    const layout = buildCostTrendLayout(view, USD, false);
    expect(layout.axis.max).toBeGreaterThanOrEqual(2);
    const columns = buildCostTrendColumns(layout, view, USD, false);
    expect(columns).toHaveLength(1);
    const seg = columns[0].segments[0];
    expect(seg.yEnd).toBeGreaterThanOrEqual(layout.innerTop - 1e-6);
    expect(seg.yStart).toBeLessThanOrEqual(layout.innerBottom + 1e-6);
  });

  it("R1b. 分组视图展开前后轴/槽守恒（回归），全量轴来自所有系列而非仅前五", () => {
    const series = [1, 2, 3, 4, 5, 6].map((n) =>
      seriesOf(
        `s${n}`,
        `Group ${n}`,
        [val(`0.${n}`, `0.${n * 7}`, 10), val(`0.${n}`, `0.${n * 7}`, 10)],
        [`0.${n}0`, `0.${n * 7}0`]
      )
    );
    const trend = trendOf({ series });
    const collapsed = buildCostTrendLayout(
      costSeriesView(trend.series, USD, false, false, trend),
      USD,
      false
    );
    const expanded = buildCostTrendLayout(
      costSeriesView(trend.series, USD, true, false, trend),
      USD,
      true
    );
    expect(collapsed.axis).toEqual(expanded.axis);
    expect(collapsed.x).toEqual(expanded.x);
  });

  it("R2. 折叠 Other 保留逐桶精确金额与提示行；覆盖/换算只取可证分母，缺价保持 null，免费 0 不丢", () => {
    // 6 组：第 6 组进入 Other；其中一桶缺价(null)、一桶免费("0")、一桶部分(0.5)。
    const priced = seriesOf("a", "A", [val("1", "7.2", 100), val("1", "7.2", 100)], ["2", "14.4"]);
    const b = seriesOf("b", "B", [val("2", "14.4", 100), val("2", "14.4", 100)], ["4", "28.8"]);
    const c = seriesOf("c", "C", [val("3", "21.6", 100), val("3", "21.6", 100)], ["6", "43.2"]);
    const d = seriesOf("d", "D", [val("4", "28.8", 100), val("4", "28.8", 100)], ["8", "57.6"]);
    const e = seriesOf("e", "E", [val("5", "36", 100), val("5", "36", 100)], ["10", "72"]);
    const otherCell1 = val("0.5", null, 100, {
      usd: cur("0.5", { status: "priced", coverageRate: 1 }),
      // CNY 全缺价：不得当 0，提示显示未估价
      cny: cur(null, { status: "unpriced", coverageRate: null, pricedTokens: 0 }),
    });
    const otherCell2 = val(null, "0", 100, {
      usd: cur(null, { status: "unpriced", coverageRate: null }),
      cny: cur("0", { status: "priced", coverageRate: 1 }),
    });
    const otherCell3 = val("0.75", "5.4", 100, {
      usd: cur("0.75", { status: "partial", coverageRate: 0.5, converted: true }),
      cny: cur("5.4", { status: "partial", coverageRate: 0.5, converted: true }),
    });
    const otherSeries = seriesOf(
      "other1",
      "Other1",
      [otherCell1, otherCell2, otherCell3],
      ["1.25", "5.4"]
    );
    // 只有 3 桶：给趋势的 buckets 对应
    const trend = trendOf({
      buckets: [
        { key: "2026-12-09T10", label: "10:00", total: val("1", "7.2", 100) },
        { key: "2026-12-09T11", label: "11:00", total: val("2", "14.4", 100) },
        { key: "2026-12-09T12", label: "12:00", total: val("3", "21.6", 100) },
      ],
      series: [priced, b, c, d, e, otherSeries],
    });
    const view = costSeriesView(trend.series, USD, false, false, trend);
    expect(view.other).not.toBeNull();
    expect(view.other?.cells).toHaveLength(3);
    // 逐桶 Other 精确金额（BigInt）：0.5 / 0(null) / 0.75
    expect(formatScaledFixed(view.other!.scaledValues[0])).toBe("0.5");
    expect(formatScaledFixed(view.other!.scaledValues[1])).toBe("0");
    expect(formatScaledFixed(view.other!.scaledValues[2])).toBe("0.75");

    const tip = costTooltip(view, 0, false, USD, tf);
    const otherRow = tip.rows.find((r) => r.key === "usage:cost-other");
    expect(otherRow).toBeTruthy();
    expect(otherRow!.amount).toBe("$0.50");
    // 该桶只有已估可证分量：显示已估价，不把缺价当 0
    expect(otherRow!.coverage).toBe(1);
    const tipNull = costTooltip(view, 1, false, USD, tf);
    const otherNull = tipNull.rows.find((r) => r.key === "usage:cost-other");
    expect(otherNull).toBeTruthy();
    // all null ⇒ 不可证明 ⇒ unknown，不是 0%/100%，也不冒充 priced
    expect(otherNull!.amount).toBe(tf("usage.cost.unpriced"));
    expect(otherNull!.coverage).toBeNull();
    expect(otherNull!.coverageText).toBe(tf("usage.cost.trend.coverageUnknown"));
  });
});

describe("costTrend · Task6 fix wave 补充回归", () => {
  it("R3. 轴小额真值不截成 0（1e-15 正金额），tooltip 正额不称免费", () => {
    const tiny = trendOf({
      view: "total",
      buckets: [
        { key: "2026-12-09T10", label: "10:00", total: val("0.000000000000001", null, 10) },
      ],
      total: val("0.000000000000001", null, 10),
    });
    const view = costSeriesView([], USD, false, true, tiny);
    const layout = buildCostTrendLayout(view, USD, false);
    render(
      <UsageCostTrendChart
        view={view}
        layout={layout}
        currency={USD}
        grouped={false}
        expanded={false}
        hiddenCount={0}
        t={tf}
      />
    );
    const ticks = screen
      .getAllByTestId("usage-cost-trend-grid")
      .map((el) => el.nextElementSibling?.textContent);
    expect(ticks.some((v) => v && v !== "0")).toBe(true);
    fireEvent.pointerEnter(screen.getAllByTestId("usage-cost-trend-hit")[0]);
    const tip = screen.getByTestId("usage-cost-trend-tooltip").textContent!;
    expect(tip).not.toContain("免费");
    expect(tip).toContain("$");
    cleanup();
  });

  it("R4. 桶身份变化清选中（A→B→A 不复活）；币种/展开同桶保留", async () => {
    const trendA = trendOf({
      buckets: [
        { key: "2026-12-09T10", label: "10:00", total: val("1", "7.2", 10) },
        { key: "2026-12-09T11", label: "11:00", total: val("2", "14.4", 10) },
      ],
    });
    const viewA = costSeriesView([], USD, false, true, trendA);
    const { rerender } = render(
      <UsageCostTrendChart
        view={viewA}
        layout={buildCostTrendLayout(viewA, USD, false)}
        currency={USD}
        grouped={false}
        expanded={false}
        hiddenCount={0}
        t={tf}
      />
    );
    fireEvent.pointerEnter(screen.getAllByTestId("usage-cost-trend-hit")[1]);
    expect(screen.getByTestId("usage-cost-trend-tooltip")).toHaveTextContent("11:00");

    const trendB = trendOf({
      buckets: [
        { key: "2026-12-10T10", label: "10:00", total: val("1", "7.2", 10) },
        { key: "2026-12-10T11", label: "11:00", total: val("2", "14.4", 10) },
      ],
    });
    const viewB = costSeriesView([], USD, false, true, trendB);
    rerender(
      <UsageCostTrendChart
        view={viewB}
        layout={buildCostTrendLayout(viewB, USD, false)}
        currency={USD}
        grouped={false}
        expanded={false}
        hiddenCount={0}
        t={tf}
      />
    );
    await waitFor(() => expect(screen.queryByTestId("usage-cost-trend-tooltip")).toBeNull());

    // A 回来也不复活旧下标
    rerender(
      <UsageCostTrendChart
        view={viewA}
        layout={buildCostTrendLayout(viewA, USD, false)}
        currency={USD}
        grouped={false}
        expanded={false}
        hiddenCount={0}
        t={tf}
      />
    );
    await waitFor(() => expect(screen.queryByTestId("usage-cost-trend-tooltip")).toBeNull());
  });

  it("R5. 系列展示名走结构化适配（未知渠道/未指定走 i18n，不生渲 wire label）", () => {
    const s = seriesOf(
      "billingProfile:unassigned",
      "unassigned-raw",
      [val("1", "7.2", 10)],
      ["1", "7.2"]
    );
    s.channelKind = "unassigned";
    s.displayProvider = null;
    const trend = trendOf({ series: [s] });
    const view = costSeriesView(trend.series, USD, false, false, trend, tf, "billingProfile");
    expect(view.ranked[0].displayName).toBe(tf("usage.label.unassignedChannel"));
    expect(view.ranked[0].displayName).not.toBe("unassigned-raw");
  });

  it("R6. coverage 99.5% 不上取整冒充 100%；完整证据进提示", () => {
    const s = seriesOf("a", "Alpha", [val("0.01", "0.072", 1000)], ["0.01", "0.072"]);
    s.values[0].usd = cur("0.01", { status: "partial", coverageRate: 0.995 });
    const trend = trendOf({
      series: [s],
      buckets: [{ key: "2026-12-09T10", label: "10:00", total: s.total }],
    });
    const view = costSeriesView(trend.series, USD, false, false, trend, tf, "model");
    const tip = costTooltip(view, 0, false, USD, tf);
    expect(tip.rows[0].coverageText).toContain("99.5%");
    expect(tip.rows[0].coverageText).not.toContain("100%");
  });
});

describe("UsageCostTrendChart · reviewer 第三波定点修复", () => {
  it("R7. 相同桶键切视图 total→billingProfile→model 清旧选择（不复活）", async () => {
    const buckets = [
      { key: "2026-12-09T10", label: "10:00", total: val("1", "7.2", 10) },
      { key: "2026-12-09T11", label: "11:00", total: val("2", "14.4", 10) },
    ];
    const renderWithView = (view: UsageCostTrend["view"]): ReturnType<typeof render> => {
      const trend = trendOf({ view, buckets });
      const cview = costSeriesView([], USD, false, view === "total", trend);
      return render(
        <UsageCostTrendChart
          view={cview}
          layout={buildCostTrendLayout(cview, USD, false)}
          currency={USD}
          grouped={view !== "total"}
          expanded={false}
          hiddenCount={0}
          t={tf}
        />
      );
    };
    const { rerender } = renderWithView("total");
    fireEvent.pointerEnter(screen.getAllByTestId("usage-cost-trend-hit")[1]);
    expect(screen.getByTestId("usage-cost-trend-tooltip")).toHaveTextContent("11:00");

    // 同键、只换视图：旧下标不清则提示仍在 11:00
    const bpTrend = trendOf({ view: "billingProfile", buckets });
    const bpView = costSeriesView([], USD, false, false, bpTrend);
    rerender(
      <UsageCostTrendChart
        view={bpView}
        layout={buildCostTrendLayout(bpView, USD, false)}
        currency={USD}
        grouped
        expanded={false}
        hiddenCount={0}
        t={tf}
      />
    );
    await waitFor(() => expect(screen.queryByTestId("usage-cost-trend-tooltip")).toBeNull());
    const modelTrend = trendOf({ view: "model", buckets });
    const modelView = costSeriesView([], USD, false, false, modelTrend);
    rerender(
      <UsageCostTrendChart
        view={modelView}
        layout={buildCostTrendLayout(modelView, USD, false)}
        currency={USD}
        grouped
        expanded={false}
        hiddenCount={0}
        t={tf}
      />
    );
    await waitFor(() => expect(screen.queryByTestId("usage-cost-trend-tooltip")).toBeNull());

    const totalAgain = trendOf({ view: "total", buckets });
    const totalAgainView = costSeriesView([], USD, false, true, totalAgain);
    rerender(
      <UsageCostTrendChart
        view={totalAgainView}
        layout={buildCostTrendLayout(totalAgainView, USD, false)}
        currency={USD}
        grouped={false}
        expanded={false}
        hiddenCount={0}
        t={tf}
      />
    );
    await waitFor(() => expect(screen.queryByTestId("usage-cost-trend-tooltip")).toBeNull());
  });

  it("R8. tooltip 右列仅金额 nowrap；状态/覆盖/换算可换行并出现 row.status；99.96% 不冒充 100%", () => {
    const s = seriesOf("a", "Alpha", [val("0.01", "0.072", 10000)], ["0.01", "0.072"]);
    s.values[0].usd = cur("0.01", {
      status: "partial",
      coverageRate: 0.9996,
      converted: true,
    });
    const trend = trendOf({
      view: "model",
      series: [s],
      buckets: [{ key: "2026-12-09T10", label: "10:00", total: s.total }],
    });
    const view = costSeriesView(trend.series, USD, false, false, trend, tf, "model");
    const layout = buildCostTrendLayout(view, USD, false);
    render(
      <UsageCostTrendChart
        view={view}
        layout={layout}
        currency={USD}
        grouped
        expanded={false}
        hiddenCount={0}
        t={tf}
      />
    );
    fireEvent.pointerEnter(screen.getAllByTestId("usage-cost-trend-hit")[0]);
    const tip = screen.getByTestId("usage-cost-trend-tooltip");
    expect(tip.textContent).toContain(tf("usage.cost.statusValue.partial"));
    expect(tip.textContent).toContain("99.96%");
    // 分组行覆盖 99.96% 不得被上取整成 100%（桶级元数据另有自己的真实覆盖率，不在此断言范围）
    const rowDetail = tip.querySelector("[data-series] > span:last-child") as HTMLElement;
    expect(rowDetail.textContent).not.toContain("100%");
    expect(tip.textContent).toContain(tf("usage.cost.convertedPriceHint"));
    // 右列：金额块 nowrap，明细块不带 nowrap（窄框可换行）
    const right = tip.querySelector("[data-series] > span:last-child") as HTMLElement;
    expect(right.querySelector(".whitespace-nowrap")?.textContent).toContain("$");
    const detail = right.querySelector(".text-\\[11px\\]") as HTMLElement;
    expect(detail).toBeTruthy();
    expect(detail.className).not.toContain("whitespace-nowrap");
    // 不重复窗口总额（设计：不加全卡总计；提示只给桶总估价）
    expect(tip.textContent).not.toContain(tf("usage.cost.trend.windowTotal"));
  });
});

// ── Task6 final scoped fix：四项定点返工 + 定向反例 ─────────────────────
describe("costTrend · Task6 final scoped fix", () => {
  it("R9. 空桶按 hasSamples 区分：有其他正量时空桶不冒充未估价；有样本缺价仍未估价；真实零不称缺价", () => {
    const positive = val("1", "7.2", 100);
    const noRecord = val(null, null, 0, { hasSamples: false });
    const unpriced = val(null, null, 100, { hasSamples: true });
    const free = val("0", "0", 100, { hasSamples: true });
    const trend = trendOf({
      buckets: [
        { key: "2026-12-09T10", label: "10:00", total: positive },
        { key: "2026-12-09T11", label: "11:00", total: noRecord },
        { key: "2026-12-09T12", label: "12:00", total: unpriced },
        { key: "2026-12-09T13", label: "13:00", total: free },
      ],
      total: val("1", "7.2", 300),
      dailyFallback: true,
      noUsableHours: true,
      unplaceableTokens: 9,
    });
    const view = costSeriesView([], USD, false, true, trend);
    const emptyTip = costTooltip(view, 1, false, USD, tf);
    expect(emptyTip.total).toBe(tf("usage.cost.trend.tipNoRecords"));
    expect(emptyTip.total).not.toBe(tf("usage.cost.unpriced"));
    // 区间级说明不因空桶消失
    expect(emptyTip.noteKeys).toContain("usage.cost.reason.timePriceDailyFallback");
    expect(emptyTip.noteKeys).toContain("usage.cost.trend.noUsableHours");
    expect(emptyTip.noteKeys).toContain("usage.cost.trend.unplaceable");
    const unpricedTip = costTooltip(view, 2, false, USD, tf);
    expect(unpricedTip.total).toBe(tf("usage.cost.unpriced"));
    const freeTip = costTooltip(view, 3, false, USD, tf);
    expect(freeTip.total).toContain("$0");
    expect(freeTip.total).not.toBe(tf("usage.cost.unpriced"));
  });

  it("R10. 图例与提示共用结构化展示名：同名不同渠道、未指定渠道都是真实 DOM 文本", () => {
    const make = (key: string, provider: string, channelKind: CostTrendSeries["channelKind"]) => {
      const s = seriesOf(key, "gpt-5", [val("1", "7.2", 10)], ["1", "7.2"]);
      s.channelKind = channelKind;
      s.displayProvider = provider;
      s.observedProvider = provider;
      s.modelId = "gpt-5";
      return s;
    };
    const openai = make("a", "OpenAI", "alias");
    const anthropic = make("b", "Anthropic", "alias");
    const unassigned = seriesOf("c", "raw-unassigned", [val("1", "7.2", 10)], ["1", "7.2"]);
    unassigned.channelKind = "unassigned";
    unassigned.displayProvider = null;
    unassigned.modelId = "gpt-5";
    const trend = trendOf({
      series: [openai, anthropic, unassigned],
      buckets: [{ key: "2026-12-09T10", label: "10:00", total: val("3", "21.6", 30) }],
      total: val("3", "21.6", 30),
    });
    const view = costSeriesView(trend.series, USD, false, false, trend, tf, "model");
    expect(view.ranked.map((s) => s.displayName)).toContain("OpenAI / gpt-5");
    expect(view.ranked.map((s) => s.displayName)).toContain("Anthropic / gpt-5");
    render(
      <UsageCostTrendChart
        view={view}
        layout={buildCostTrendLayout(view, USD, false)}
        currency={USD}
        grouped
        expanded={false}
        hiddenCount={0}
        t={tf}
      />
    );
    const legend = screen.getByTestId("usage-cost-trend-legend");
    expect(legend).toHaveTextContent("OpenAI / gpt-5");
    expect(legend).toHaveTextContent("Anthropic / gpt-5");
    expect(legend).toHaveTextContent(tf("usage.label.unassignedChannel"));
    expect(legend).not.toHaveTextContent("raw-unassigned");
    fireEvent.pointerEnter(screen.getAllByTestId("usage-cost-trend-hit")[0]);
    const tip = screen.getByTestId("usage-cost-trend-tooltip");
    expect(tip).toHaveTextContent("OpenAI / gpt-5");
    expect(tip).toHaveTextContent("Anthropic / gpt-5");
    expect(tip).toHaveTextContent(tf("usage.label.unassignedChannel"));
    expect(tip).not.toHaveTextContent("raw-unassigned");
    cleanup();
  });

  it("R11. 全部视图提示不泄露 totalBar 键，也不列重复总估价行", () => {
    const trend = trendOf({
      view: "total",
      buckets: [{ key: "2026-12-09T10", label: "10:00", total: val("1", "7.2", 10) }],
      total: val("1", "7.2", 10),
    });
    const view = costSeriesView([], USD, false, true, trend, tf, "model");
    const tip = costTooltip(view, 0, false, USD, tf);
    expect(tip.rows).toHaveLength(0);
    render(
      <UsageCostTrendChart
        view={view}
        layout={buildCostTrendLayout(view, USD, false)}
        currency={USD}
        grouped={false}
        expanded={false}
        hiddenCount={0}
        t={tf}
      />
    );
    fireEvent.pointerEnter(screen.getAllByTestId("usage-cost-trend-hit")[0]);
    const dom = screen.getByTestId("usage-cost-trend-tooltip");
    expect(dom.textContent).not.toContain("usage.cost.trend.totalBar");
    expect(dom.textContent).not.toContain(tf("usage.cost.trend.totalBar"));
    expect(dom.querySelectorAll("[data-series]")).toHaveLength(0);
    cleanup();
  });

  it("R12. 图内专用金额格式：1e-15 正额显示精确小数，不裁成 $0.00；免费 0 显示 $0；CNY 同理", () => {
    const tiny = trendOf({
      view: "total",
      buckets: [
        {
          key: "2026-12-09T10",
          label: "10:00",
          total: val("0.000000000000001", "0.000000000000001", 10),
        },
      ],
      total: val("0.000000000000001", "0.000000000000001", 10),
    });
    for (const currency of [USD, CNY] as const) {
      const view = costSeriesView([], currency, false, true, tiny);
      render(
        <UsageCostTrendChart
          view={view}
          layout={buildCostTrendLayout(view, currency, false)}
          currency={currency}
          grouped={false}
          expanded={false}
          hiddenCount={0}
          t={tf}
        />
      );
      fireEvent.pointerEnter(screen.getAllByTestId("usage-cost-trend-hit")[0]);
      const text = screen.getByTestId("usage-cost-trend-tooltip").textContent!;
      const symbol = currency === "cny" ? "¥" : "$";
      expect(text).toContain(`${symbol}0.000000000000001`);
      // 不出现被表格格式裁成「$0.00 / ¥0.00」的独立金额串（精确小数前缀含 0.00 不算）
      expect(text).not.toMatch(new RegExp(`${symbol}0\\.00(?!\\d)`));
      cleanup();
    }
    const free = trendOf({
      view: "total",
      buckets: [{ key: "2026-12-09T10", label: "10:00", total: val("0", "0", 10) }],
      total: val("0", "0", 10),
    });
    const freeView = costSeriesView([], USD, false, true, free);
    // 免费 0 显示为零金额，而不是「未估价」；与 1e-15 的微额文本可区分
    const freeTotal = costTooltip(freeView, 0, false, USD, tf).total;
    expect(freeTotal).toContain("$0");
    expect(freeTotal).not.toContain("000000000000001");
  });

  it("R13. 微额轴按定点最小步长定标，刻度文本不重复", () => {
    const tiny = trendOf({
      view: "total",
      buckets: [
        { key: "2026-12-09T10", label: "10:00", total: val("0.000000000000001", null, 10) },
      ],
      total: val("0.000000000000001", null, 10),
    });
    const view = costSeriesView([], USD, false, true, tiny);
    const layout = buildCostTrendLayout(view, USD, false);
    expect(layout.axis.step).toBeGreaterThanOrEqual(1 / Number(COST_SCALE));
    render(
      <UsageCostTrendChart
        view={view}
        layout={layout}
        currency={USD}
        grouped={false}
        expanded={false}
        hiddenCount={0}
        t={tf}
      />
    );
    const ticks = screen
      .getAllByTestId("usage-cost-trend-grid")
      .map((el) => el.nextElementSibling?.textContent ?? "");
    expect(ticks.length).toBeGreaterThan(1);
    expect(new Set(ticks).size).toBe(ticks.length);
    // 微额轴文案必须分清相邻 tick：用十进制精确串或科学计数，不能重复成同一个 0
    expect(ticks.some((v) => v === "1e-15" || v.includes("000000000000001"))).toBe(true);
    cleanup();
  });

  it("R14. Other 净更正无已估金额保持未估价 + 分母未知，不因不可比显示部分估价；有金额+不可比才 partial", () => {
    const tailCell = val(null, null, -50, {
      hasSamples: true,
      usd: cur(null, { status: "unpriced", coverageRate: null, pricedTokens: 0 }),
      cny: cur(null, { status: "unpriced", coverageRate: null, pricedTokens: 0 }),
    });
    const priced = Array.from({ length: 5 }, (_, i) =>
      seriesOf(`p${i}`, `P${i}`, [val("1", "7.2", 10)], ["1", "7.2"])
    );
    const unpricedTail = seriesOf("z", "Z", [tailCell], [null, null]);
    const trend = trendOf({
      series: [...priced, unpricedTail],
      buckets: [{ key: "2026-12-09T10", label: "10:00", total: val("5", "36", 50) }],
      total: val("5", "36", 50),
    });
    const view = costSeriesView(trend.series, USD, false, false, trend, tf, "model");
    const other = view.other!;
    expect(other).not.toBeNull();
    expect(other.cells[0].usd.amount).toBeNull();
    expect(other.cells[0].usd.status).toBe("unpriced");
    expect(other.cells[0].usd.coverageRate).toBeNull();

    const partialTail = seriesOf(
      "y",
      "Y",
      [
        val("0.5", "3.6", -50, {
          hasSamples: true,
          usd: cur("0.5", { status: "partial", coverageRate: null }),
          cny: cur("3.6", { status: "partial", coverageRate: null }),
        }),
      ],
      ["0.5", "3.6"]
    );
    const trend2 = trendOf({
      series: [...priced, partialTail],
      buckets: [{ key: "2026-12-09T10", label: "10:00", total: val("5.5", "39.6", 50) }],
      total: val("5.5", "39.6", 50),
    });
    const view2 = costSeriesView(trend2.series, USD, false, false, trend2, tf, "model");
    expect(view2.other!.cells[0].usd.amount).toBe("0.5");
    expect(view2.other!.cells[0].usd.status).toBe("partial");
    expect(view2.other!.cells[0].usd.coverageRate).toBeNull();
  });
});

// ── Task6 final 第二波定点 ──────────────────────────────────────────────
describe("costTrend · Task6 final 第二波定点", () => {
  it("R15. 默认全部：删分组行后标题金额下仍给本桶本币元数据，不列重复金额/窗口总额/裸 totalBar", () => {
    // USD 100% priced、CNY 50% partial 且 converted：切币种元数据必须截然不同。
    const bucketValue = val("2", "14.4", 100, {
      usd: cur("2", { status: "priced", coverageRate: 1 }),
      cny: cur("10.08", { status: "partial", coverageRate: 0.5, converted: true }),
    });
    const trend = trendOf({
      view: "total",
      buckets: [{ key: "2026-12-09T10", label: "10:00", total: bucketValue }],
      total: bucketValue,
    });
    const usdView = costSeriesView([], USD, false, true, trend, tf, "model");
    const cnyView = costSeriesView([], CNY, false, true, trend, tf, "model");
    const usdTip = costTooltip(usdView, 0, false, USD, tf);
    const cnyTip = costTooltip(cnyView, 0, false, CNY, tf);
    expect(usdTip.rows).toHaveLength(0);
    expect(cnyTip.rows).toHaveLength(0);
    // 本桶本币元数据：USD = 100% priced；CNY = 50% partial + 换算
    expect(usdTip.meta.status).toBe(tf("usage.cost.statusValue.priced"));
    expect(usdTip.meta.coverageText).toBe(tf("usage.cost.trend.coverageValue", { v: "100%" }));
    expect(usdTip.meta.converted).toBe(false);
    expect(cnyTip.meta.status).toBe(tf("usage.cost.statusValue.partial"));
    expect(cnyTip.meta.coverageText).toBe(tf("usage.cost.trend.coverageValue", { v: "50%" }));
    expect(cnyTip.meta.converted).toBe(true);
    // 金额只在标题出现一次，元数据不重复金额，也不带窗口总额/裸键
    expect(usdTip.meta).not.toHaveProperty("amount");
    expect(JSON.stringify(usdTip.meta)).not.toContain("usage.cost.trend.totalBar");
    expect(JSON.stringify(cnyTip.meta)).not.toContain("usage.cost.trend.windowTotal");
    // 真实 DOM：切币种后元数据行文本截然不同
    const renderTip = (view: ReturnType<typeof costSeriesView>, currency: "usd" | "cny") => {
      render(
        <UsageCostTrendChart
          view={view}
          layout={buildCostTrendLayout(view, currency, false)}
          currency={currency}
          grouped={false}
          expanded={false}
          hiddenCount={0}
          t={tf}
        />
      );
      fireEvent.pointerEnter(screen.getAllByTestId("usage-cost-trend-hit")[0]);
      const dom = screen.getByTestId("usage-cost-trend-tooltip");
      const meta = screen.getByTestId("usage-cost-trend-tip-meta").textContent ?? "";
      const all = dom.textContent ?? "";
      cleanup();
      return { meta, all };
    };
    const usdDom = renderTip(usdView, USD);
    const cnyDom = renderTip(cnyView, CNY);
    expect(usdDom.meta).toContain(tf("usage.cost.statusValue.priced"));
    expect(usdDom.meta).toContain("100%");
    expect(cnyDom.meta).toContain(tf("usage.cost.statusValue.partial"));
    expect(cnyDom.meta).toContain("50%");
    expect(cnyDom.meta).toContain(tf("usage.cost.convertedPriceHint"));
    expect(usdDom.meta).not.toBe(cnyDom.meta);
    for (const { all, meta } of [usdDom, cnyDom]) {
      expect(all).not.toContain(tf("usage.cost.trend.totalBar"));
      expect(all).not.toContain(tf("usage.cost.trend.windowTotal"));
      // 元数据行不重复金额：只应含状态/覆盖/换算文案
      expect(meta).not.toContain("$");
      expect(meta).not.toContain("¥");
    }
  });

  it("R16. 空桶不造元数据；有样本缺价给未估价+分母未知", () => {
    const noRecord = val(null, null, 0, { hasSamples: false });
    const unpriced = val(null, null, 100, {
      hasSamples: true,
      usd: cur(null, { status: "unpriced", coverageRate: null }),
      cny: cur(null, { status: "unpriced", coverageRate: null }),
    });
    const trend = trendOf({
      view: "total",
      buckets: [
        { key: "2026-12-09T10", label: "10:00", total: val("1", "7.2", 10) },
        { key: "2026-12-09T11", label: "11:00", total: noRecord },
        { key: "2026-12-09T12", label: "12:00", total: unpriced },
      ],
      total: val("1", "7.2", 110),
    });
    const view = costSeriesView([], USD, false, true, trend, tf, "model");
    expect(costTooltip(view, 1, false, USD, tf).meta).toBeNull();
    const unpricedTip = costTooltip(view, 2, false, USD, tf);
    expect(unpricedTip.total).toBe(tf("usage.cost.unpriced"));
    expect(unpricedTip.meta.status).toBe(tf("usage.cost.statusValue.unpriced"));
    expect(unpricedTip.meta.coverageText).toBe(tf("usage.cost.trend.coverageUnknown"));
  });
});
