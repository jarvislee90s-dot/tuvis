// Task 1 修复独立门禁：柱轴、尾部柱色、同中心对齐、静态点与 Other 净额。
// 不依赖 Task2 改中的 grouped-trend / v2-page 集成测试；这里直接验纯层与组件几何。
import { render, screen } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { GroupedUsageTrendChart } from "@/components/usage/GroupedUsageTrendChart";
import {
  OTHER_SERIES_KEY,
  TREND_TOP_N,
  barSeriesOf,
  bucketTip,
  buildGroupedTrendView,
  fullStackBounds,
  layoutGroupedTrend,
  signedStackBoundsOf,
  type GroupedTrendView,
} from "@/lib/usage/groupedTrend";
import { TAIL_COOL_RAMP, TAIL_WARM_RAMP, paletteVarsAt } from "@/lib/usage/trendGeometry";
import type { GroupedTrendSeries, UsageGroupedTrend } from "@/types/usageV2";

function series(key: string, values: number[]): GroupedTrendSeries {
  return {
    key,
    label: key,
    sourceIds: ["codex"],
    billingProfileId: null,
    attributionKind: "unknown",
    channelKey: null,
    channelKind: null,
    displayProvider: null,
    observedProvider: null,
    observedProviders: [],
    hasEmptyProvider: false,
    modelId: key,
    totalTokens: values.reduce((a, b) => a + b, 0),
    values,
  };
}

function trend(groups: GroupedTrendSeries[]): UsageGroupedTrend {
  const buckets = ["2026-10-14", "2026-10-15"].map((key, i) => ({
    key,
    label: key,
    totalTokens: groups.reduce((sum, s) => sum + (s.values[i] ?? 0), 0),
  }));
  return {
    groupBy: "model",
    granularity: "day",
    buckets,
    series: groups,
    totalTokens: buckets.reduce((sum, b) => sum + b.totalTokens, 0),
    previousTotalTokens: null,
  };
}

describe("grouped-trend-bars 修复门禁", () => {
  it("1. [修复] 柱轴按全量正负分量定标：前五 5×10 + 尾部 ±4 可见，折叠/展开同轴", () => {
    const data = trend([
      ...Array.from({ length: 5 }, (_, i) => series(`t${i}`, [10, 10])),
      series("plus", [4, 0]),
      series("minus", [-4, 0]),
    ]);
    const view = buildGroupedTrendView(data);
    // 全量正/负分量外沿必须是 54 / -4（旧 signed 累计会把 -4 埋进净值）。
    expect(fullStackBounds(view)).toEqual({ min: -4, max: 54 });
    const folded = layoutGroupedTrend(view, "stacked", false);
    const expanded = layoutGroupedTrend(view, "stacked", true);
    expect(folded.axis).toEqual(expanded.axis);
    expect(folded.axis.min).toBeLessThanOrEqual(-4);
    expect(folded.axis.max).toBeGreaterThanOrEqual(54);
    // 可见层也落在轴内（前五 50 + 灰段 ±4），不因折叠丢失负向读数。
    const foldedSeries = barSeriesOf(view, "stacked", false);
    expect(signedStackBoundsOf(foldedSeries, view.buckets.length)).toEqual({
      min: -4,
      max: 54,
    });
  });

  it("2. [修复] 尾部柱色走冷暖坡，第六不为红、不出现 var 插值", () => {
    const data = trend([
      ...Array.from({ length: 5 }, (_, i) => series(`t${i}`, [10 - i, 10 - i])),
      series("f", [4, 4]),
      series("g", [3, 3]),
      series("h", [2, 2]),
      series("i", [1, 1]),
    ]);
    const view = buildGroupedTrendView(data);
    const sixth = view.series[TREND_TOP_N];
    expect(sixth.barColor).toBe(TAIL_COOL_RAMP[0].bar);
    expect(sixth.color).not.toBe(TAIL_COOL_RAMP[0].bar);
    expect(sixth.barColor).not.toMatch(/^var\(/);
    // 第七名进入暖坡首色（4 个尾部 = 2 冷 + 2 暖），不是循环红。
    expect(view.series[TREND_TOP_N + 2].barColor).toBe(TAIL_WARM_RAMP[0].bar);
    // 前五仍取主题变量柱面色，Other 仍是灰（保留主读数语义）。
    expect(view.top[0].barColor).toMatch(/^var\(--usage-series-1-bar\)$/);
    expect(view.other?.barColor).toBe("var(--usage-series-other-bar)");
    expect(view.other?.key).toBe(OTHER_SERIES_KEY);
  });

  it("3. [修复] 同槽中心：柱中心、刻度 x、命中中心、光标 x 一致且首末不越界", () => {
    const data = trend([
      ...Array.from({ length: 5 }, (_, i) => series(`t${i}`, [10, 10])),
      series("f", [4, 4]),
    ]);
    const view: GroupedTrendView = buildGroupedTrendView(data);
    const folded = layoutGroupedTrend(view, "stacked", false);
    const centers = folded.x;
    // 等宽槽中心：首末各留半槽，全部落在绘图区内。
    const slot = (860 - 58) / centers.length;
    expect(centers[0]).toBeCloseTo(58 + slot / 2, 6);
    expect(centers[centers.length - 1]).toBeCloseTo(860 - slot / 2, 6);
    expect(centers[0]).toBeGreaterThan(58);
    expect(centers[centers.length - 1]).toBeLessThan(860);
    // 相邻中心间距恒等于槽宽（柱/刻度/命中/光标同中心）。
    for (let i = 1; i < centers.length; i += 1) {
      expect(centers[i] - centers[i - 1]).toBeCloseTo(slot, 6);
    }
  });

  it("4. [修复] 尾部折线与柱面成对取色：第六非循环红，4 尾=2冷2暖，11+不 NaN", () => {
    const data = trend([
      ...Array.from({ length: 5 }, (_, i) => series(`t${i}`, [20 - i, 20 - i])),
      ...Array.from({ length: 6 }, (_, i) => series(`tail${i}`, [10 - i, 10 - i])),
    ]);
    const view = buildGroupedTrendView(data);
    // 第六名线色/柱色 = paletteVarsAt 同阶成对，不再循环前五。
    const sixth = view.series[TREND_TOP_N];
    const pair = paletteVarsAt(TREND_TOP_N, view.series.length);
    expect(sixth.color).toBe(pair.line);
    expect(sixth.barColor).toBe(pair.bar);
    expect(sixth.color).toBe(TAIL_COOL_RAMP[0].line);
    // 4 个尾部：2 冷 + 2 暖，线色与柱色都落在对应坡上。
    const four = trend([
      ...Array.from({ length: 5 }, (_, i) => series(`t${i}`, [10, 10])),
      series("f", [4, 4]),
      series("g", [3, 3]),
      series("h", [2, 2]),
      series("i", [1, 1]),
    ]);
    const tail4 = buildGroupedTrendView(four).series.slice(TREND_TOP_N);
    expect(tail4.map((s) => s.color)).toEqual([
      TAIL_COOL_RAMP[0].line,
      TAIL_COOL_RAMP[1].line,
      TAIL_WARM_RAMP[0].line,
      TAIL_WARM_RAMP[1].line,
    ]);
    expect(tail4.map((s) => s.barColor)).toEqual([
      TAIL_COOL_RAMP[0].bar,
      TAIL_COOL_RAMP[1].bar,
      TAIL_WARM_RAMP[0].bar,
      TAIL_WARM_RAMP[1].bar,
    ]);
    // 11 个尾部（超单侧三色插值）不产生 NaN / 无效 CSS 色。
    const many = trend([
      ...Array.from({ length: 5 }, (_, i) => series(`t${i}`, [100 - i, 100 - i])),
      ...Array.from({ length: 11 }, (_, i) => series(`tail${i}`, [50 - i, 50 - i])),
    ]);
    for (const s of buildGroupedTrendView(many).series.slice(TREND_TOP_N)) {
      expect(s.color).toMatch(/^#[0-9a-f]{6}$/i);
      expect(s.barColor).toMatch(/^#[0-9a-f]{6}$/i);
    }
  });

  it("5. [修复] 独立单桶非零：无焦点也有静态点，cy 为折线上缘", () => {
    const data = trend([series("a", [7, 3])]);
    const view = buildGroupedTrendView(data);
    const layout = layoutGroupedTrend(view, "separate", false);
    render(
      <GroupedUsageTrendChart
        view={view}
        layout={layout}
        mode="separate"
        expanded={false}
        activeIndex={null}
        tip={null}
        idPrefix="static-mark"
        t={((key: string) => key) as never}
        onActivate={vi.fn()}
        onClear={vi.fn()}
      />
    );
    const marks = screen.queryAllByTestId("usage-trend-mark");
    expect(marks).toHaveLength(2);
    marks.forEach((mark, index) => {
      expect(mark.getAttribute("cx")).toBe(String(layout.x[index]));
      expect(Number(mark.getAttribute("cy"))).toBeCloseTo(
        layout.y(view.series[0].values[index]),
        2
      );
    });
    // 无 tooltip、无焦点：静态点就已可见。
    expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull();
    expect(document.activeElement).not.toBe(screen.getByTestId("usage-trend-svg"));
  });

  it("6. [修复] Other 行显示主净额 2 与副分量 +4/-2；抵消主读数 0", () => {
    const data = trend([
      ...Array.from({ length: 5 }, (_, i) => series(`t${i}`, [10, 10])),
      series("plus", [4, 0]),
      series("neg", [-2, 0]),
    ]);
    const view = buildGroupedTrendView(data);
    const tip = bucketTip(view, 0, false);
    const row = tip.rows.find((r) => r.key === OTHER_SERIES_KEY);
    expect(row).toBeTruthy();
    expect(row!.value).toBe(2); // 主净额 = +4 + -2
    expect(row!.components).toEqual({ positive: 4, negative: -2 });

    render(
      <GroupedUsageTrendChart
        view={view}
        layout={layoutGroupedTrend(view, "stacked", false)}
        mode="stacked"
        expanded={false}
        activeIndex={0}
        tip={tip}
        idPrefix="other-net"
        t={
          ((key: string, opts?: Record<string, unknown>) =>
            opts?.v !== undefined ? `总计 ${opts.v}` : key) as never
        }
        onActivate={vi.fn()}
        onClear={vi.fn()}
      />
    );
    const tipEl = screen.getByTestId("usage-trend-tooltip");
    const otherRow = tipEl.querySelector(`[data-series="${OTHER_SERIES_KEY}"]`);
    expect(otherRow).toBeTruthy();
    // 主读数是净值 2，分量 +4/-2 只是副行，不能替代主读数。
    expect(otherRow!.textContent).toContain("2");
    expect(otherRow!.textContent).toContain("4");
    expect(otherRow!.textContent).toContain("-2");
    expect(otherRow!.getAttribute("data-net")).toBe("2");
    expect(otherRow!.getAttribute("data-components")).toBe("4/-2");

    // 完全相抵：主读数必须是 0，分量仍保留。
    const cancel = trend([
      ...Array.from({ length: 5 }, (_, i) => series(`t${i}`, [10, 10])),
      series("plus", [4, 0]),
      series("neg", [-4, 0]),
    ]);
    const cancelView = buildGroupedTrendView(cancel);
    const cancelRow = bucketTip(cancelView, 0, false).rows.find((r) => r.key === OTHER_SERIES_KEY);
    expect(cancelRow!.value).toBe(0);
    expect(cancelRow!.components).toEqual({ positive: 4, negative: -4 });
  });
});
