// Task 4 · 四维分组趋势卡：纯数据/几何（排名、Top5 + 其他、轴、路径、提示）与卡片行为。
//
// 纪律：
//  * 机器可验证的行为全部走纯层或受控组件；视觉验收归 Task 7。
//  * 数值不截零、不把各系列峰值相加；独立轴看可见单项峰值，堆积轴看逐桶总峰值。
//  * 展开前后桶键、桶总量、堆积轴与总上沿路径必须相等；模式/展开/语言不换色。
//  * 空账本与「没量到 token」（全零）不画测量线。
import { readFileSync } from "node:fs";
import path from "node:path";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeAll, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import { groupDisplayName } from "@/lib/usage/distributionV2";
import { GroupedUsageTrendCard } from "@/components/usage/UsageTrendCard";
import {
  OTHER_COLOR_VAR,
  OTHER_SERIES_KEY,
  bucketTip,
  bucketTotals,
  buildGroupedTrendView,
  fmtSignedTokens,
  groupedSeriesName,
  tipValue,
  tooltipPlacement,
  layoutGroupedTrend,
  rawSeriesPeak,
  rawStackPeak,
} from "@/lib/usage/groupedTrend";
import { barWidthOf, buildBarColumns, paletteVarsAt } from "@/lib/usage/trendGeometry";
import type { GroupedTrendSeries, UsageGroupedTrend } from "@/types/usageV2";

const tf = i18n.t.bind(i18n);

beforeAll(async () => {
  await i18n.changeLanguage("zh");
});

const sum = (values: readonly number[]): number => values.reduce((a, b) => a + b, 0);

/** 派发「离开」并指定 relatedTarget：Event.relatedTarget 只读，fireEvent 的
 *  Object.assign 会抛 TypeError，这里用 defineProperty 构造真实运行时形态（含 Window）。
 *  React 的 onPointerLeave 由 pointerout/pointerover 合成，必须派发可冒泡的 pointerout。 */
function leaveTo(target: EventTarget, relatedTarget: EventTarget | null): void {
  const event = new Event("pointerout", { bubbles: true });
  Object.defineProperty(event, "relatedTarget", { configurable: true, value: relatedTarget });
  target.dispatchEvent(event);
}

function series(
  key: string,
  values: number[],
  extra: Partial<GroupedTrendSeries> = {}
): GroupedTrendSeries {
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
    modelId: null,
    totalTokens: sum(values),
    values,
    ...extra,
  };
}

function trendOf(
  bucketKeys: string[],
  seriesList: GroupedTrendSeries[],
  opts: {
    granularity?: "hour" | "day";
    totals?: number[];
    previousTotalTokens?: number | null;
  } = {}
): UsageGroupedTrend {
  const granularity = opts.granularity ?? (bucketKeys[0]?.includes("T") ? "hour" : "day");
  const buckets = bucketKeys.map((key, index) => ({
    key,
    label:
      granularity === "hour"
        ? `${key.slice(11)}:00`
        : `${Number(key.slice(5, 7))}/${Number(key.slice(8, 10))}`,
    totalTokens: opts.totals?.[index] ?? sum(seriesList.map((s) => s.values[index] ?? 0)),
  }));
  return {
    groupBy: "model",
    granularity,
    buckets,
    series: seriesList,
    totalTokens: buckets.reduce((total, bucket) => total + bucket.totalTokens, 0),
    previousTotalTokens: opts.previousTotalTokens ?? null,
  };
}

/** 七组夹具：窗口合计严格递减，桶值非负；前五 + 其他可逐桶守恒。 */
function sevenSeriesTrend(): UsageGroupedTrend {
  return trendOf(
    ["2026-10-14", "2026-10-15"],
    [
      series("a", [60, 40], { modelId: "gpt-5", displayProvider: "OpenAI" }),
      series("b", [50, 40], { modelId: "gpt-5-mini", displayProvider: "OpenAI" }),
      series("c", [40, 40], { modelId: "claude-sonnet-4-5", displayProvider: "Anthropic" }),
      series("d", [35, 35], { modelId: "deepseek-v4.1-flash", displayProvider: "DeepSeek" }),
      series("e", [30, 30], { modelId: "glm-5.3", displayProvider: "Zhipu" }),
      series("f", [25, 25], { modelId: "kimi-k2", displayProvider: "Moonshot" }),
      series("g", [20, 20], { modelId: "qwen3-max", displayProvider: "Alibaba" }),
    ]
  );
}

const cardProps = {
  groupBy: "model" as const,
  onGroupByChange: vi.fn(),
  mode: "stacked" as const,
  onModeChange: vi.fn(),
  expanded: false,
  onExpandedChange: vi.fn(),
  loading: false,
  busy: false,
  errorMessage: null as string | null,
  retryLabel: "重试",
  onRetry: vi.fn(),
  title: tf("usage.card.trend"),
  loadingLabel: tf("common.loading"),
  emptyLabel: "暂无数据",
  t: tf,
};

describe("grouped-trend 纯层", () => {
  it("1. 反例 A=[5,0]、B=[0,3]、C=[2,2]：总量 [7,5]，独立峰值 5、堆积峰值 7（不是 10）", () => {
    const data = trendOf(
      ["2026-10-14", "2026-10-15"],
      [series("A", [5, 0]), series("B", [0, 3]), series("C", [2, 2])]
    );
    const view = buildGroupedTrendView(data);
    expect(bucketTotals(view)).toEqual([7, 5]);
    expect(rawSeriesPeak(view, false)).toBe(5);
    expect(rawStackPeak(view)).toBe(7);

    const separate = layoutGroupedTrend(view, "separate", false);
    const stacked = layoutGroupedTrend(view, "stacked", false);
    expect(separate.axis.max).toBeGreaterThanOrEqual(5);
    expect(separate.axis.max).toBeLessThan(10);
    expect(stacked.axis.max).toBeGreaterThanOrEqual(7);
    expect(stacked.axis.max).toBeLessThan(10);
  });

  it("2. 七组：按窗口合计降序、同值按稳定 key、前五 + 其他逐桶守恒", () => {
    const view = buildGroupedTrendView(sevenSeriesTrend());
    expect(view.series.map((s) => s.key)).toEqual(["a", "b", "c", "d", "e", "f", "g"]);
    expect(view.top.map((s) => s.key)).toEqual(["a", "b", "c", "d", "e"]);
    expect(view.other).not.toBeNull();
    for (let index = 0; index < view.buckets.length; index += 1) {
      const topSum = view.top.reduce((total, s) => total + s.values[index], 0);
      expect(topSum + (view.other?.values[index] ?? 0)).toBe(view.buckets[index].totalTokens);
    }

    // 同值按 key 升序：b / a 同总量时 a 在前。
    const tie = buildGroupedTrendView(
      trendOf(["2026-10-15"], [series("b", [60]), series("a", [60])])
    );
    expect(tie.series.map((s) => s.key)).toEqual(["a", "b"]);
  });

  it("3. 稳定色序：同数据切模式/展开/换语言不换色；换窗口按新排名重排", () => {
    const view = buildGroupedTrendView(sevenSeriesTrend());
    const colors = new Map(view.series.map((s) => [s.key, s.color]));
    // 前五确定分配五种系列色；尾部真实组按冷/暖坡真实色 + 稳定虚线（不共用其他专色）。
    expect(view.top.map((s) => s.color)).toEqual(
      [1, 2, 3, 4, 5].map((n) => `var(--usage-series-${n})`)
    );
    expect(colors.get("a")).toBe("var(--usage-series-1)");
    // 尾部第六名起用冷坡真色对（paletteVarsAt，line #505aa0 / bar #979eda），
    // 不再循环前五色折线变量；第七名仍在冷坡（2+2 分配）。
    const coldFirst = paletteVarsAt(5, 7);
    expect(coldFirst).toEqual({ line: "#505aa0", bar: "#979eda" });
    expect(colors.get("f")).toBe(coldFirst.line);
    expect(view.series[5].barColor).toBe(coldFirst.bar);
    expect(colors.get("g")).toBe(paletteVarsAt(6, 7).line);
    expect(colors.get("f")).not.toBe(OTHER_COLOR_VAR);
    expect(view.series[5].dash).not.toBeNull();
    expect(view.series[6].dash).not.toBeNull();
    expect(view.top.every((s) => s.dash === null)).toBe(true);
    expect(view.other?.color).toBe(OTHER_COLOR_VAR);
    expect(view.other?.dash).toBeNull();

    const expanded = layoutGroupedTrend(view, "stacked", true);
    const separate = layoutGroupedTrend(view, "separate", false);
    for (const layer of [...expanded.layers, ...separate.layers]) {
      const expected = layer.key === OTHER_SERIES_KEY ? OTHER_COLOR_VAR : colors.get(layer.key);
      expect(layer.color).toBe(expected);
    }

    // 换语言不换色：同一数据用英文 t 重建，色序完全一致。
    const en = (key: string) => (key === "usage.trend.other" ? "Other" : key);
    const english = buildGroupedTrendView(sevenSeriesTrend(), en);
    expect(english.series.map((s) => s.color)).toEqual(view.series.map((s) => s.color));

    const reversed = buildGroupedTrendView(
      trendOf(
        ["2026-10-15"],
        [
          series("a", [10]),
          series("b", [90]),
          series("c", [50]),
          series("d", [40]),
          series("e", [30]),
          series("f", [20]),
        ]
      )
    );
    expect(reversed.series.map((s) => s.key)).toEqual(["b", "c", "d", "e", "f", "a"]);
    expect(reversed.series[0].color).toBe(view.series[0].color);
  });

  it("4. 未知模型与其他不撞：其他用专用中性色，未知模型是普通系列色", () => {
    const unknown = series("unknown", [40, 40], {
      label: "",
      modelId: "",
      sourceIds: ["codex"],
      channelKind: "unassigned",
      channelKey: "unassigned",
    });
    const data = trendOf(
      ["2026-10-14", "2026-10-15"],
      [
        unknown,
        series("b", [30, 30], { modelId: "gpt-5" }),
        series("c", [25, 25], { modelId: "gpt-5-mini" }),
        series("d", [20, 20], { modelId: "claude-sonnet-4-5" }),
        series("e", [15, 15], { modelId: "glm-5.3" }),
        series("f", [10, 10], { modelId: "kimi-k2" }),
      ]
    );
    const view = buildGroupedTrendView(data);
    const unknownView = view.series.find((s) => s.key === "unknown")!;
    expect(unknownView.color).not.toBe(OTHER_COLOR_VAR);
    expect(groupedSeriesName(unknownView, "model", tf)).toContain(tf("usage.label.unknownModel"));
    expect(view.other?.color).toBe(OTHER_COLOR_VAR);
    expect(view.other?.key).not.toBe(unknownView.key);

    const collapsed = bucketTip(view, 0, false, tf);
    const otherRow = collapsed.rows.find((row) => row.key === OTHER_SERIES_KEY);
    expect(otherRow?.label).toBe(tf("usage.trend.other"));
    expect(otherRow?.color).toBe(OTHER_COLOR_VAR);
  });

  it("5. 展开前后桶键、桶总量、堆积轴、总上沿路径相等；展开只增加层", () => {
    const view = buildGroupedTrendView(sevenSeriesTrend());
    const collapsed = layoutGroupedTrend(view, "stacked", false);
    const expanded = layoutGroupedTrend(view, "stacked", true);
    expect(expanded.bucketKeys).toEqual(collapsed.bucketKeys);
    // 同数据从零重建（模拟刷新）后桶总量仍一致，展开不是重算口径
    expect(bucketTotals(buildGroupedTrendView(sevenSeriesTrend()))).toEqual(bucketTotals(view));
    expect(expanded.axis).toEqual(collapsed.axis);
    expect(expanded.totalEdge).toBe(collapsed.totalEdge);
    expect(collapsed.layers.map((l) => l.key)).toEqual(["a", "b", "c", "d", "e", OTHER_SERIES_KEY]);
    expect(expanded.layers.map((l) => l.key)).toEqual(["a", "b", "c", "d", "e", "f", "g"]);
  });

  it("6. 历史净更正为负：不截零、层上缘 = 下缘 + 值、轴容纳负边界、总上沿用实际桶和", () => {
    const data = trendOf(["2026-10-14", "2026-10-15"], [series("A", [5, -2]), series("B", [0, 3])]);
    const view = buildGroupedTrendView(data);
    expect(view.series[0].values).toEqual([5, -2]);
    const layout = layoutGroupedTrend(view, "stacked", true);
    expect(layout.layers[0].upper).toEqual([5, -2]);
    expect(layout.layers[1].lower).toEqual([5, -2]);
    expect(layout.layers[1].upper).toEqual([5, 1]);
    expect(layout.axis.min).toBeLessThan(0);
    expect(layout.totalEdge).not.toContain("NaN");
    expect(bucketTotals(view)).toEqual([5, 1]);
  });

  it("7. 单桶可选、路径有限；空账本与全零不画测量线", () => {
    const single = buildGroupedTrendView(
      trendOf(["2026-10-15"], [series("a", [4])], { granularity: "day" })
    );
    const layout = layoutGroupedTrend(single, "stacked", false);
    expect(layout.x).toHaveLength(1);
    expect(layout.layers[0].linePath.startsWith("M ")).toBe(true);
    expect(layout.layers[0].linePath).not.toContain("NaN");
    // 单桶也可选：提示给出完整日期与总量
    const singleTip = bucketTip(single, 0, false, tf);
    expect(singleTip.fullLabel).toBe("2026-10-15");
    expect(singleTip.total).toBe(4);

    expect(buildGroupedTrendView(trendOf([], [])).hasData).toBe(false);
    expect(buildGroupedTrendView(trendOf(["2026-10-15"], [series("a", [0])])).hasData).toBe(false);
    expect(
      buildGroupedTrendView(trendOf(["2026-10-15"], [series("a", [0]), series("b", [0])])).hasData
    ).toBe(false);
  });

  it("8b. 小时提示跨午夜：23 时段显示 23:00–23:59，不越到次日", () => {
    const view = buildGroupedTrendView(
      trendOf(["2026-10-15T23"], [series("a", [7])], { granularity: "hour" })
    );
    const tip = bucketTip(view, 0, false, tf);
    expect(tip.fullLabel).toBe("2026-10-15 23:00–23:59");
  });

  it("8. 紧凑时段只抽稀标签、不丢桶", () => {
    const keys = Array.from({ length: 30 }, (_, i) => `2026-09-${String(i + 1).padStart(2, "0")}`);
    const view = buildGroupedTrendView(
      trendOf(keys, [
        series(
          "a",
          keys.map((_, i) => i + 1)
        ),
      ])
    );
    const layout = layoutGroupedTrend(view, "separate", false);
    expect(layout.x).toHaveLength(30);
    expect(layout.labelIndexes.length).toBeLessThan(30);
    expect(layout.labelIndexes).toContain(0);
    expect(layout.labelIndexes).toContain(29);
  });

  it("9. 小时/日提示：完整时间、总计、折叠前五 + 其他、展开明细", () => {
    const data = trendOf(
      ["2026-10-15T08"],
      [
        series("a", [10], { modelId: "gpt-5" }),
        series("b", [9], { modelId: "gpt-5-mini" }),
        series("c", [8], { modelId: "claude-sonnet-4-5" }),
        series("d", [7], { modelId: "deepseek-v4.1-flash" }),
        series("e", [6], { modelId: "glm-5.3" }),
        series("f", [0], { modelId: "kimi-k2" }),
        series("g", [5], { modelId: "qwen3-max" }),
      ],
      { granularity: "hour" }
    );
    const view = buildGroupedTrendView(data);
    const collapsed = bucketTip(view, 0, false, tf);
    expect(collapsed.fullLabel).toBe("2026-10-15 08:00–08:59");
    expect(collapsed.total).toBe(45);
    expect(collapsed.rows.map((row) => row.key)).toEqual([
      "a",
      "b",
      "c",
      "d",
      "e",
      OTHER_SERIES_KEY,
    ]);
    expect(collapsed.rows.every((row) => row.value !== 0)).toBe(true);

    const expanded = bucketTip(view, 0, true, tf);
    expect(expanded.rows.map((row) => row.key)).toEqual(["a", "b", "c", "d", "e", "g"]);
    expect(expanded.rows.some((row) => row.key === OTHER_SERIES_KEY)).toBe(false);

    const empty = bucketTip(
      buildGroupedTrendView(trendOf(["2026-10-15"], [series("a", [0])], { granularity: "day" })),
      0,
      false,
      tf
    );
    expect(empty.fullLabel).toBe("2026-10-15");
    expect(empty.total).toBe(0);
    expect(empty.rows).toEqual([]);
  });

  it("10. 主题色 token 在浅/深两档都声明（前五、其他、总上沿）", () => {
    const css = readFileSync(path.join(process.cwd(), "src/index.css"), "utf8");
    for (const selector of [":root", ".dark"]) {
      const block = new RegExp(`${selector}\\s*\\{([\\s\\S]*?)\\n\\}`).exec(css)?.[1] ?? "";
      for (const name of [
        "--usage-series-1",
        "--usage-series-2",
        "--usage-series-3",
        "--usage-series-4",
        "--usage-series-5",
        "--usage-series-other",
        "--usage-total-edge",
      ]) {
        expect(block, `${selector} 缺 ${name}`).toContain(name);
      }
    }
  });
});

describe("grouped-trend fix round1（阻断项与边界）", () => {
  it("B1. 独立折叠只画前五：5 组 [5,5] + 尾 2 组 [4,0] ⇒ 5 条线、原始峰 5、首桶提示 Other 8", () => {
    const groups = [
      series("a", [5, 5]),
      series("b", [5, 5]),
      series("c", [5, 5]),
      series("d", [5, 5]),
      series("e", [5, 5]),
      series("f", [4, 0]),
      series("g", [4, 0]),
    ];
    const data = trendOf(
      ["2026-10-14", "2026-10-15"],
      groups,
      // 桶总量为各组之和：首桶 5×5+4+4=33，次桶 25
      { totals: [33, 25] }
    );
    const view = buildGroupedTrendView(data);
    const layout = layoutGroupedTrend(view, "separate", false);
    expect(layout.layers.map((l) => l.key)).toEqual(["a", "b", "c", "d", "e"]);
    expect(layout.layers).toHaveLength(5);
    expect(rawSeriesPeak(view, false)).toBe(5);
    expect(layout.axis.max).toBeLessThan(10);
    expect(rawStackPeak(view)).toBe(33);
    const tip = bucketTip(view, 0, false, tf);
    const other = tip.rows.find((row) => row.key === OTHER_SERIES_KEY);
    expect(other?.value).toBe(8);
    expect(tip.total).toBe(33);

    // 图例也只列前五：折叠独立模式不显示 Other，尾组 f/g 不出现在图例。
    render(<GroupedUsageTrendCard {...cardProps} data={data} mode="separate" />);
    expect(screen.getAllByTestId("usage-trend-line")).toHaveLength(5);
    expect(screen.queryByTestId("usage-trend-legend-f")).toBeNull();
    expect(screen.queryByTestId("usage-trend-legend-g")).toBeNull();
    expect(screen.queryByTestId(`usage-trend-legend-${OTHER_SERIES_KEY}`)).toBeNull();
    cleanup();
  });

  it("B2. 历史净更正：折叠/展开共用全量稳定累计轴，上沿坐标与轴恒等，全量层在域内", () => {
    const groups = [
      ...Array.from({ length: 5 }, (_, i) => series(`t${i}`, [10, 10])),
      series("spike", [100, -100]),
      series("dip", [-100, 100]),
    ];
    const data = trendOf(["2026-10-14", "2026-10-15"], groups, { totals: [50, 50] });
    const view = buildGroupedTrendView(data);
    const folded = layoutGroupedTrend(view, "stacked", false);
    const expanded = layoutGroupedTrend(view, "stacked", true);
    expect(expanded.axis).toEqual(folded.axis);
    // 全量累计的真实边界：中段深谷 -50、峰 150；轴必须覆盖两者（圆整向外之后仍包含）。
    expect(folded.axis.min).toBeLessThanOrEqual(-50);
    expect(folded.axis.max).toBeGreaterThanOrEqual(150);
    for (const layer of expanded.layers) {
      for (const value of layer.upper) {
        expect(value).toBeGreaterThanOrEqual(expanded.axis.min);
        expect(value).toBeLessThanOrEqual(expanded.axis.max);
      }
    }
    // 全量最后一层上缘 = 桶总量；上沿路径 y 坐标与轴投影恒等
    const last = expanded.layers[expanded.layers.length - 1];
    expect(last.upper).toEqual([50, 50]);
    expect(expanded.totalEdge).toBe(folded.totalEdge);
    // 路径数字为 x,y 交替；只看 y（奇数位）是否落在绘图区 [top, baseY]。
    const coords = (expanded.totalEdge ?? "").match(/-?\d+\.?\d*/g)?.map(Number) ?? [];
    const ys = coords.filter((_, index) => index % 2 === 1);
    expect(ys.length).toBeGreaterThan(0);
    for (const y of ys) {
      expect(y).toBeGreaterThanOrEqual(10);
      expect(y).toBeLessThanOrEqual(expanded.baseY);
    }
    expect(expanded.y(50)).toBe(folded.y(50));
  });

  it("B3. 提示与区间摘要保留符号，仅不列 0（5 与 -8 ⇒ 总计 -3）", () => {
    const data = trendOf(
      ["2026-10-15"],
      [series("pos", [5]), series("neg", [-8]), series("zero", [0])],
      { totals: [-3] }
    );
    const view = buildGroupedTrendView(data);
    const tip = bucketTip(view, 0, true, tf);
    expect(tip.total).toBe(-3);
    expect(tip.rows.map((row) => row.key)).toEqual(["pos", "neg"]);
    expect(tip.rows.map((row) => row.value)).toEqual([5, -8]);
    expect(tipValue(-8, "zh")).toBe("-8");
    expect(fmtSignedTokens(-12000, "zh")).toBe("-1.20万");
    expect(fmtSignedTokens(5, "zh")).toBe("5");

    // 卡片区间摘要同样带符号（不是 0），提示/摘要同一口径。
    render(<GroupedUsageTrendCard {...cardProps} data={data} mode="stacked" />);
    expect(screen.getByTestId("usage-trend-total")).toHaveTextContent("-3");
    cleanup();
  });

  it("B4. 非悬浮态可辨：独立模式画折线（无总上沿点），堆积模式画实色柱段", () => {
    const data = sevenSeriesTrend();
    const separate = render(<GroupedUsageTrendCard {...cardProps} data={data} mode="separate" />);
    expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull();
    expect(screen.getAllByTestId("usage-trend-line")).toHaveLength(5);
    expect(screen.queryByTestId("usage-trend-total-edge")).toBeNull();
    separate.unmount();

    render(<GroupedUsageTrendCard {...cardProps} data={data} mode="stacked" />);
    // 堆积不画折线/总量线/上沿点，只画柱段与细白分隔。
    expect(screen.queryByTestId("usage-trend-line")).toBeNull();
    expect(screen.queryByTestId("usage-trend-total-edge")).toBeNull();
    expect(screen.queryByTestId("usage-trend-total-mark")).toBeNull();
    expect(screen.getAllByTestId("usage-trend-bar")).toHaveLength(12);
    cleanup();
  });

  it("B5. 提示区域内移动不关闭；提示 Escape 退回图表且不立刻重开", () => {
    render(<GroupedUsageTrendCard {...cardProps} data={sevenSeriesTrend()} />);
    const svg = screen.getByTestId("usage-trend-svg");
    fireEvent.pointerEnter(screen.getAllByTestId("usage-trend-hit")[0]);
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();
    const tip = screen.getByTestId("usage-trend-tooltip");
    // 从图进入提示：relatedTarget 在绘图区域内 ⇒ 不关闭（提示自身吞掉 pointer 事件）。
    fireEvent.pointerLeave(svg, { relatedTarget: tip });
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();
    fireEvent.pointerEnter(tip);
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();
    // 提示尺寸有真实/可用空间上限，长无空格标签按任意位置换行，数值不挤压。
    expect(tip.className).toContain("max-h-[min(16rem,60vh)]");
    expect(tip.style.maxWidth.endsWith("px")).toBe(true);
    expect(tip.style.maxWidth).not.toContain("%");
    const label = tip.querySelector("[class*='overflow-wrap:anywhere']");
    expect(label).toBeTruthy();
    // 提示可聚焦并 Escape：关闭 + 焦点回图表，且不因 focus 立刻重开。
    tip.focus();
    fireEvent.keyDown(tip, { key: "Escape" });
    expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull();
    expect(document.activeElement).toBe(svg);
    expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull();
    cleanup();
  });

  it("B6. 尾部真实组线型稳定；换范围/维度清提示，同数据展开/换模式保留", () => {
    const view = buildGroupedTrendView(sevenSeriesTrend());
    expect(view.series[5].dash).toBe("6 3");
    expect(view.series[6].dash).toBe("2 3");

    const { rerender } = render(<GroupedUsageTrendCard {...cardProps} data={sevenSeriesTrend()} />);
    fireEvent.pointerEnter(screen.getAllByTestId("usage-trend-hit")[0]);
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();

    // 同一数据：切模式 / 展开保留提示
    rerender(<GroupedUsageTrendCard {...cardProps} data={sevenSeriesTrend()} mode="separate" />);
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();
    rerender(<GroupedUsageTrendCard {...cardProps} data={sevenSeriesTrend()} expanded />);
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();

    // 换范围：桶身份变了 ⇒ 提示清理（不冒充新桶）
    const nextRange = trendOf(
      ["2026-10-16", "2026-10-17"],
      [
        series("a", [70, 30]),
        series("b", [50, 40]),
        series("c", [40, 40]),
        series("d", [35, 35]),
        series("e", [30, 30]),
        series("f", [25, 25]),
        series("g", [20, 20]),
      ]
    );
    rerender(<GroupedUsageTrendCard {...cardProps} data={nextRange} />);
    expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull();

    // 换维度同样清理（桶身份含维度），不把旧提示挂到新维度。
    rerender(<GroupedUsageTrendCard {...cardProps} data={sevenSeriesTrend()} />);
    fireEvent.pointerEnter(screen.getAllByTestId("usage-trend-hit")[0]);
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();
    rerender(<GroupedUsageTrendCard {...cardProps} data={sevenSeriesTrend()} groupBy="tool" />);
    expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull();
    cleanup();
  });
});

describe("grouped-trend fix round2（焦点/定位/选择清理）", () => {
  it("R1. 提示内有焦点时鼠标离开图表/提示整体不清提示、不卸载", async () => {
    render(<GroupedUsageTrendCard {...cardProps} data={sevenSeriesTrend()} />);
    fireEvent.pointerEnter(screen.getAllByTestId("usage-trend-hit")[0]);
    const tip = screen.getByTestId("usage-trend-tooltip");
    tip.focus();
    const area = tip.parentElement as HTMLElement;
    const hit = screen.getAllByTestId("usage-trend-hit")[0];
    // 出 WebView：relatedTarget 为 Window（非 Node）——不抛异常、有焦点时不收起。
    expect(() => leaveTo(hit, window)).not.toThrow();
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();
    // blur 不冒泡，React 的 onBlurCapture 对应原生 focusout；用它模拟焦点离开区域。
    fireEvent.focusOut(area, { relatedTarget: null });
    leaveTo(hit, document.body);
    await waitFor(() => expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull());
    cleanup();
  });

  it("R2. relatedTarget=Window 且未聚焦：安全收起（Node 判定，不 contains 非 Node）", async () => {
    render(<GroupedUsageTrendCard {...cardProps} data={sevenSeriesTrend()} />);
    fireEvent.pointerEnter(screen.getAllByTestId("usage-trend-hit")[1]);
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();
    const area = screen.getByTestId("usage-trend-tooltip").parentElement as HTMLElement;
    // 从图表内部的命中层离开到 Window（最贴近真实的 pointerout 来源）。
    const hit = screen.getAllByTestId("usage-trend-hit")[1];
    expect(() => leaveTo(hit, window)).not.toThrow();
    void area;
    await waitFor(() => expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull());
    cleanup();
  });

  it("R2b. hover→Tab 聚焦提示→pointerleave→Tab 离区域：立即收起（不再补发 pointerleave）", async () => {
    render(<GroupedUsageTrendCard {...cardProps} data={sevenSeriesTrend()} />);
    const hits = screen.getAllByTestId("usage-trend-hit");
    fireEvent.pointerEnter(hits[0]);
    const tip = screen.getByTestId("usage-trend-tooltip");
    // Tab 进入提示（焦点在区域内，指针随后离开）。
    fireEvent.focus(tip);
    leaveTo(hits[0], window);
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();
    // 焦点最后一个离开：只发 focusOut，不再发 pointerleave，也应立即收起。
    fireEvent.focusOut(tip, { relatedTarget: null });
    await waitFor(() => expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull());
    cleanup();
  });

  it("R2c. 反序：指针仍在内、焦点先离开不收起；指针随后离开才收起", async () => {
    render(<GroupedUsageTrendCard {...cardProps} data={sevenSeriesTrend()} />);
    const hits = screen.getAllByTestId("usage-trend-hit");
    fireEvent.pointerEnter(hits[0]);
    const tip = screen.getByTestId("usage-trend-tooltip");
    fireEvent.focus(tip);
    // 焦点先离开，但指针仍在区域内 ⇒ 不收起。
    fireEvent.focusOut(tip, { relatedTarget: null });
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();
    // 指针最后一个离开 ⇒ 收起。
    leaveTo(hits[0], document.body);
    await waitFor(() => expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull());
    cleanup();
  });

  it("R3. 横向定位：670 容器靠右锚点左翻，右缘=anchor-8（实际宽 150 也不留 178 间隙）", () => {
    const anchor = 670 * 0.54;
    const placement = tooltipPlacement(anchor, 670, 320, 8);
    expect(placement).toEqual({
      left: anchor - 8,
      width: 320,
      translateX: -100,
      side: "left",
    });
    // 左翻右缘 = left（translateX -100），与提示实际宽度无关：
    // 实际 150 时左缘 = anchor-8-150，而不是按 320 预留的 anchor-8-320。
    expect(placement.left).toBeCloseTo(anchor - 8, 6);
    expect(placement.left - 150).toBeCloseTo(anchor - 158, 6);
    expect(placement.left - 150).toBeGreaterThan(8);
    // 右缘仍在容器内（anchor 在容器内且 left=anchor-8<670）。
    expect(placement.left).toBeLessThanOrEqual(670 - 8);

    // 左侧放不下时右翻：左缘 = anchor + gap，maxWidth 320。
    const rightSide = tooltipPlacement(100, 670, 320, 8);
    expect(rightSide).toEqual({ left: 108, width: 320, translateX: 0, side: "right" });
    expect(rightSide.left + 320).toBeLessThanOrEqual(670 - 8);

    // 两侧都放不下首选宽度：夹紧（left=gap，宽度=容器-2gap），长提示不越界。
    const narrow = tooltipPlacement(60, 200, 320, 8);
    expect(narrow.side).toBe("clamped");
    expect(narrow.left).toBe(8);
    expect(narrow.width).toBe(184);
    expect(narrow.left + narrow.width).toBeLessThanOrEqual(200 - 8);

    // 真实渲染：请求靠右锚点（hover 右半桶），断言 px left + translateX(-100%)。
    // jsdom 量不到布局，容器宽度回退 viewBox 880；最右锚点 860 左翻后右缘 = 852。
    render(<GroupedUsageTrendCard {...cardProps} data={sevenSeriesTrend()} />);
    const hits = screen.getAllByTestId("usage-trend-hit");
    fireEvent.pointerEnter(hits[hits.length - 1]);
    const tip = screen.getByTestId("usage-trend-tooltip");
    expect(tip.style.left.endsWith("px")).toBe(true);
    expect(tip.style.maxWidth.endsWith("px")).toBe(true);
    expect(tip.style.transform).toBe("translateX(-100%)");
    cleanup();
  });

  it("R4. A→B→A 真正清空旧选择；仅同查询的模式/展开保留", () => {
    const { rerender } = render(<GroupedUsageTrendCard {...cardProps} data={sevenSeriesTrend()} />);
    fireEvent.pointerEnter(screen.getAllByTestId("usage-trend-hit")[0]);
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();

    // 同一数据切模式 / 展开：保留
    rerender(<GroupedUsageTrendCard {...cardProps} data={sevenSeriesTrend()} mode="separate" />);
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();

    // A → B：清理
    const b = trendOf(
      ["2026-10-16", "2026-10-17"],
      sevenSeriesTrend().series.map((s) => series(s.key, [10, 20]))
    );
    rerender(<GroupedUsageTrendCard {...cardProps} data={b} />);
    expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull();

    // B → A（同键序回归）：仍不得复活旧选择
    rerender(<GroupedUsageTrendCard {...cardProps} data={sevenSeriesTrend()} />);
    expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull();
    // 显式重新悬浮后才恢复
    fireEvent.pointerEnter(screen.getAllByTestId("usage-trend-hit")[0]);
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();
    cleanup();
  });
});

describe("grouped-trend fix round4（提示夹紧宽度）", () => {
  it("R5. 670 容器 / 335 锚点两侧都不够 320：宽度不超首选、贴近锚点后夹紧、左右不溢出", () => {
    // 335-8-8=319 < 320、670-335-8-8=319 < 320：两侧都放不下首选宽度。
    // 旧实现返回 width=654（容器-2gap），长提示几乎遮满绘图区；应保持 <= 首选宽。
    const placement = tooltipPlacement(335, 670, 320, 8);
    expect(placement).toEqual({
      // 右翻原点 = 335+8 = 343，被右边界 670-8-320 = 342 夹紧。
      left: 342,
      width: 320,
      translateX: 0,
      side: "clamped",
    });
    expect(placement.width).toBeLessThanOrEqual(320);
    expect(placement.left).toBeGreaterThanOrEqual(8);
    expect(placement.left + placement.width).toBeLessThanOrEqual(670 - 8);
  });

  it("R6. 任意容器/锚点组合：宽度 ≤ 首选宽，实际左右均留 8px 不溢出", () => {
    for (const container of [200, 320, 480, 670, 880]) {
      for (let anchor = 0; anchor <= container; anchor += 10) {
        const placement = tooltipPlacement(anchor, container, 320, 8);
        expect(placement.width, `容器 ${container} / 锚点 ${anchor}`).toBeLessThanOrEqual(320);
        const visualLeft =
          placement.translateX === -100 ? placement.left - placement.width : placement.left;
        expect(visualLeft, `容器 ${container} / 锚点 ${anchor} 左缘`).toBeGreaterThanOrEqual(8);
        expect(
          visualLeft + placement.width,
          `容器 ${container} / 锚点 ${anchor} 右缘`
        ).toBeLessThanOrEqual(container - 8);
      }
    }
    // 既有窄容器语义不变：200 容器下 60/100 锚点都贴左间隔，宽度 = 容器 - 2×间隔。
    expect(tooltipPlacement(60, 200, 320, 8)).toEqual({
      left: 8,
      width: 184,
      translateX: 0,
      side: "clamped",
    });
    expect(tooltipPlacement(100, 200, 320, 8)).toEqual({
      left: 8,
      width: 184,
      translateX: 0,
      side: "clamped",
    });
  });
});

describe("grouped-trend 柱图呈现（Task 1）", () => {
  it("T1. 堆积展示画实色柱段 + 细白分隔，不画渐变带/总量线/圆点图例", () => {
    const data = sevenSeriesTrend();
    render(<GroupedUsageTrendCard {...cardProps} data={data} mode="stacked" />);
    // 一桶一根，段数 = 可见层数 × 桶数（前五 + 其他 = 6 层 × 2 桶 = 12 段）。
    expect(screen.getAllByTestId("usage-trend-bar")).toHaveLength(12);
    expect(screen.queryByTestId("usage-trend-band")).toBeNull();
    expect(screen.queryByTestId("usage-trend-line")).toBeNull();
    expect(screen.queryByTestId("usage-trend-mark")).toBeNull();
    expect(screen.queryByTestId("usage-trend-total-mark")).toBeNull();
    expect(screen.queryByTestId("usage-trend-total-edge")).toBeNull();
    expect(screen.queryByTestId("usage-trend-legend-total")).toBeNull();
    expect(document.querySelector("linearGradient")).toBeNull();
    // 段是纯色 rect，细白分隔是独立 path（stroke 纯白），首段无分隔。
    const bars = screen.getAllByTestId("usage-trend-bar");
    expect(bars[0].tagName.toLowerCase()).toBe("rect");
    expect(bars[0].getAttribute("fill")).toBeTruthy();
    const separators = screen.queryAllByTestId("usage-trend-bar-separator");
    expect(separators.length).toBeGreaterThan(0);
    for (const sep of separators) {
      expect(sep.getAttribute("stroke")).toBe("white");
      expect(Number(sep.getAttribute("stroke-width"))).toBeLessThanOrEqual(1);
    }
    cleanup();
  });

  it("T2. 负尾部折叠：灰色正负两段 + 带符号净量提示；前五色与槽/轴/净值展开前后不变", () => {
    const groups = [
      ...Array.from({ length: 5 }, (_, i) => series(`t${i}`, [10, 10])),
      series("tail-pos", [4, 3]),
      series("tail-neg", [-4, -2]),
    ];
    // 两桶净量：50 + (4-4) = 50，50 + (3-2) = 51；Other 首桶 +4/-4 相抵但两段都在。
    const data = trendOf(["2026-10-14", "2026-10-15"], groups);
    const view = buildGroupedTrendView(data);
    const folded = layoutGroupedTrend(view, "stacked", false);
    const expanded = layoutGroupedTrend(view, "stacked", true);
    expect(folded.axis).toEqual(expanded.axis);
    expect(bucketTotals(view)).toEqual([50, 51]);
    const foldedBars = buildBarColumns({
      series: [...view.top, view.other!].map((s) => ({
        key: s.key,
        values: s.values,
        positiveValues: s.positiveValues,
        negativeValues: s.negativeValues,
        color: s.barColor,
        isOther: s.key === OTHER_SERIES_KEY,
      })),
      bucketCount: 2,
      x: folded.x,
      width: barWidthOf(folded.width - 58 - 20, 2),
      y: folded.y,
    });
    const otherSegments = foldedBars[0].segments.filter((s) => s.isOther);
    expect(otherSegments).toHaveLength(2);
    expect(otherSegments.map((s) => s.value)).toEqual([4, -4]);
    expect(otherSegments.map((s) => s.color)).toEqual([view.other!.barColor, view.other!.barColor]);

    const { rerender } = render(<GroupedUsageTrendCard {...cardProps} data={data} />);
    fireEvent.pointerEnter(screen.getAllByTestId("usage-trend-hit")[0]);
    const tip = screen.getByTestId("usage-trend-tooltip");
    // 首桶净量 10×5 + 4 - 4 = 50，提示显净值而非柱高。
    expect(tip).toHaveTextContent("50");
    const otherRow = tip.querySelector(`[data-series="${OTHER_SERIES_KEY}"]`);
    expect(otherRow).toBeTruthy();
    // 同桶 +4/-4 相抵：提示保留方向明细而不是把 0 冒充无数据。
    expect(otherRow).toHaveTextContent("4 / -4");
    // 展开只拆灰段：槽、轴、净量都不变，提示仍是净值。
    rerender(<GroupedUsageTrendCard {...cardProps} data={data} expanded />);
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();
    cleanup();
  });

  it("T3. 纯负桶：灰段只向下、轴含负极值、提示净额为负，不截成 0", () => {
    const data = trendOf(["2026-10-14"], [series("a", [-4]), series("b", [-3])], { totals: [-7] });
    const view = buildGroupedTrendView(data);
    const layout = layoutGroupedTrend(view, "stacked", false);
    expect(layout.axis.min).toBeLessThan(0);
    const columns = buildBarColumns({
      series: view.top.map((s) => ({ key: s.key, values: s.values, color: s.color })),
      bucketCount: 1,
      x: layout.x,
      width: barWidthOf(layout.width - 78, 1),
      y: layout.y,
    });
    expect(columns[0].net).toBe(-7);
    expect(columns[0].positiveTop).toBe(0);
    expect(columns[0].negativeBottom).toBe(-7);
    expect(columns[0].segments.every((s) => s.direction === -1)).toBe(true);

    render(<GroupedUsageTrendCard {...cardProps} data={data} />);
    fireEvent.pointerEnter(screen.getAllByTestId("usage-trend-hit")[0]);
    const tip = screen.getByTestId("usage-trend-tooltip");
    expect(tip).toHaveTextContent("-7");
    // 负柱补充文案区分「几何高度」与「净总量」。
    expect(tip).toHaveTextContent(tf("usage.trend.tipNegativeNote"));
    cleanup();
  });

  it("T4. 真实零 / 空窗不画假零线，摘要净值不为 0 时保留符号", () => {
    const zero = buildGroupedTrendView(
      trendOf(["2026-10-14"], [series("a", [0]), series("b", [0])], { totals: [0] })
    );
    expect(zero.hasData).toBe(false);
    render(<GroupedUsageTrendCard {...cardProps} data={zero} />);
    expect(screen.getByTestId("usage-trend-empty")).toBeTruthy();
    expect(screen.queryByTestId("usage-trend-bar")).toBeNull();
    cleanup();

    const data = trendOf(["2026-10-14"], [series("pos", [5]), series("neg", [-8])], {
      totals: [-3],
    });
    render(<GroupedUsageTrendCard {...cardProps} data={data} />);
    expect(screen.getByTestId("usage-trend-total")).toHaveTextContent("-3");
    // 峰值按实际桶净量最大值，纯负桶不截成 0。
    expect(screen.getByTestId("usage-trend-peak")).toHaveTextContent("-3");
    fireEvent.pointerEnter(screen.getAllByTestId("usage-trend-hit")[0]);
    expect(screen.getByTestId("usage-trend-tooltip")).toHaveTextContent("-3");
    cleanup();
  });

  it("T5. 首尾键盘与焦点行为保留：End 到尾桶、Escape 退焦不复开、指针/焦点离场顺序", async () => {
    render(<GroupedUsageTrendCard {...cardProps} data={sevenSeriesTrend()} />);
    const svg = screen.getByTestId("usage-trend-svg");
    fireEvent.focus(svg);
    expect(screen.getByTestId("usage-trend-tooltip")).toHaveTextContent("2026-10-14");
    fireEvent.keyDown(svg, { key: "End" });
    expect(screen.getByTestId("usage-trend-tooltip")).toHaveTextContent("2026-10-15");
    fireEvent.keyDown(svg, { key: "Home" });
    expect(screen.getByTestId("usage-trend-tooltip")).toHaveTextContent("2026-10-14");
    const tip = screen.getByTestId("usage-trend-tooltip");
    tip.focus();
    fireEvent.keyDown(tip, { key: "Escape" });
    expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull();
    expect(document.activeElement).toBe(svg);
    expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull();
    // 焦点最后离场才关闭；指针先离场但焦点仍在 ⇒ 保留。
    fireEvent.focus(svg);
    const hits = screen.getAllByTestId("usage-trend-hit");
    leaveTo(hits[0], document.body);
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();
    fireEvent.focusOut(svg, { relatedTarget: null });
    await waitFor(() => expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull());
    cleanup();
  });
});

describe("grouped-trend Task2：全部视图", () => {
  const totalProps = { ...cardProps, groupBy: "total" as const };

  it("U1. 五维按钮顺序（全部最右）、默认全部、两模式按钮禁用且均不选中", () => {
    const onMode = vi.fn();
    const { rerender } = render(
      <GroupedUsageTrendCard {...totalProps} data={sevenSeriesTrend()} onModeChange={onMode} />
    );
    const order = ["model", "tool", "billingProfile", "project", "total"];
    const buttons = order.map((dim) => screen.getByTestId(`usage-trend-group-${dim}`));
    for (let i = 1; i < buttons.length; i += 1) {
      expect(buttons[i - 1].compareDocumentPosition(buttons[i])).toBe(
        Node.DOCUMENT_POSITION_FOLLOWING
      );
    }
    expect(buttons[4]).toHaveAttribute("aria-pressed", "true");
    for (const mode of ["separate", "stacked"]) {
      const button = screen.getByTestId(`usage-trend-mode-${mode}`);
      expect(button).toBeDisabled();
      expect(button).toHaveAttribute("aria-pressed", "false");
      fireEvent.click(button);
    }
    expect(onMode).not.toHaveBeenCalled();

    // 分组视图恢复四按钮原顺序，模式按钮重新可用（记住上次模式）
    rerender(
      <GroupedUsageTrendCard
        {...cardProps}
        data={sevenSeriesTrend()}
        groupBy="model"
        mode="separate"
        onModeChange={onMode}
      />
    );
    expect(screen.getByTestId("usage-trend-group-total")).toHaveAttribute("aria-pressed", "false");
    expect(screen.getByTestId("usage-trend-mode-separate")).not.toBeDisabled();
    expect(screen.getByTestId("usage-trend-mode-separate")).toHaveAttribute("aria-pressed", "true");
    cleanup();
  });

  it("U2. 单蓝线 + 圆点 + 淡填充 + Token Y 刻度；提示只见总量、无分组图例/柱", () => {
    const data = sevenSeriesTrend();
    render(<GroupedUsageTrendCard {...totalProps} data={data} />);
    const lines = screen.getAllByTestId("usage-trend-line");
    expect(lines).toHaveLength(1);
    expect(lines[0].getAttribute("stroke")).toBe("var(--usage-accent-a)");
    expect(screen.getByTestId("usage-trend-area").getAttribute("fill")).toMatch(/^url\(/);
    expect(document.querySelector("linearGradient")).toBeTruthy();
    expect(screen.getAllByTestId("usage-trend-dot")).toHaveLength(data.buckets.length);
    expect(screen.getAllByTestId("usage-trend-grid").length).toBeGreaterThan(0);
    expect(screen.queryByTestId("usage-trend-bar")).toBeNull();
    expect(screen.queryByTestId("usage-trend-legend")).toBeNull();
    expect(screen.queryByTestId("usage-trend-expand")).toBeNull();

    // 卡头第一行 = 全量峰值 · 区间合计；第二行 = 每个点的口径说明
    expect(screen.getByTestId("usage-trend-peak")).toHaveTextContent("峰值");
    expect(screen.getByTestId("usage-trend-total")).toHaveTextContent("区间合计");
    expect(screen.getByTestId("usage-trend-summary")).toHaveTextContent("峰值");
    expect(screen.getByTestId("usage-trend-summary")).toHaveTextContent("区间合计");
    expect(screen.getByTestId("usage-trend-axis-note")).toHaveTextContent(
      tf("usage.trend.descTotal")
    );

    fireEvent.pointerEnter(screen.getAllByTestId("usage-trend-hit")[0]);
    const tip = screen.getByTestId("usage-trend-tooltip");
    expect(tip).toHaveTextContent(tf("usage.trend.tipTotal", { v: "260" }));
    expect(tip.querySelectorAll("[data-series]")).toHaveLength(0);
    cleanup();
  });

  it("U3. 全负桶：峰值/提示保留负号、轴含负值；小时提示为完整时间段", () => {
    const data = trendOf(["2026-10-15T23"], [series("a", [-4]), series("b", [-3])], {
      totals: [-7],
      granularity: "hour",
    });
    render(<GroupedUsageTrendCard {...totalProps} data={data} />);
    expect(screen.getByTestId("usage-trend-peak")).toHaveTextContent("-7");
    const axisTexts = Array.from(document.querySelectorAll("svg text")).map((el) => el.textContent);
    expect(axisTexts.some((text) => text?.startsWith("-"))).toBe(true);
    fireEvent.pointerEnter(screen.getAllByTestId("usage-trend-hit")[0]);
    const tip = screen.getByTestId("usage-trend-tooltip");
    expect(tip).toHaveTextContent("2026-10-15 23:00–23:59");
    expect(tip).toHaveTextContent("-7");
    cleanup();
  });

  it("U4. 切维度清提示；全部/模型共享同一份数据，摘要不随展开/模式变", () => {
    const { rerender } = render(
      <GroupedUsageTrendCard {...totalProps} data={sevenSeriesTrend()} />
    );
    fireEvent.pointerEnter(screen.getAllByTestId("usage-trend-hit")[0]);
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();
    const stats = screen.getByTestId("usage-trend-total").textContent;
    const peak = screen.getByTestId("usage-trend-peak").textContent;
    rerender(
      <GroupedUsageTrendCard
        {...cardProps}
        data={sevenSeriesTrend()}
        groupBy="model"
        expanded
        mode="separate"
      />
    );
    expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull();
    expect(screen.getByTestId("usage-trend-total").textContent).toBe(stats);
    expect(screen.getByTestId("usage-trend-peak").textContent).toBe(peak);
    rerender(<GroupedUsageTrendCard {...totalProps} data={sevenSeriesTrend()} />);
    expect(screen.getByTestId("usage-trend-total").textContent).toBe(stats);
    expect(screen.getAllByTestId("usage-trend-line")).toHaveLength(1);
    cleanup();
  });

  it("U5. 空窗/未量到/失败不造历史线；分组柱入口仍原样可用", () => {
    const empty = render(<GroupedUsageTrendCard {...totalProps} data={undefined} />);
    expect(screen.getByTestId("usage-trend-empty")).toBeTruthy();
    expect(screen.queryByTestId("usage-trend-svg")).toBeNull();
    empty.unmount();

    const error = render(
      <GroupedUsageTrendCard {...totalProps} data={undefined} errorMessage="boom" />
    );
    expect(screen.getByTestId("usage-trend-error")).toHaveTextContent("boom");
    error.unmount();

    render(<GroupedUsageTrendCard {...cardProps} data={sevenSeriesTrend()} />);
    expect(screen.getAllByTestId("usage-trend-bar")).toHaveLength(12);
    expect(screen.getByTestId("usage-trend-axis-note")).toHaveTextContent(
      tf("usage.trend.descStacked")
    );
    cleanup();
  });
});

describe("grouped-trend 卡片", () => {
  it("11. 默认按压模型 + 堆积；维度按钮顺序固定；模式/维度切换只回调", () => {
    const onGroup = vi.fn();
    const onMode = vi.fn();
    render(
      <GroupedUsageTrendCard
        {...cardProps}
        data={sevenSeriesTrend()}
        onGroupByChange={onGroup}
        onModeChange={onMode}
      />
    );

    const order = ["model", "tool", "billingProfile", "project"];
    const buttons = order.map((dim) => screen.getByTestId(`usage-trend-group-${dim}`));
    for (let i = 1; i < buttons.length; i += 1) {
      expect(buttons[i - 1].compareDocumentPosition(buttons[i])).toBe(
        Node.DOCUMENT_POSITION_FOLLOWING
      );
    }
    for (const dim of order) {
      expect(screen.getByTestId(`usage-trend-group-${dim}`)).toHaveAttribute(
        "aria-pressed",
        String(dim === "model")
      );
    }
    expect(screen.getByTestId("usage-trend-mode-stacked")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("usage-trend-mode-separate")).toHaveAttribute(
      "aria-pressed",
      "false"
    );

    fireEvent.click(screen.getByTestId("usage-trend-group-tool"));
    expect(onGroup).toHaveBeenCalledWith("tool");
    fireEvent.click(screen.getByTestId("usage-trend-mode-separate"));
    expect(onMode).toHaveBeenCalledWith("separate");
    cleanup();
  });

  it("12. 折叠段 = 前五 + 其他；展开段 = 全部；堆积柱不画总量线；摘要总量不随展开变", () => {
    const data = sevenSeriesTrend();
    const collapsed = render(<GroupedUsageTrendCard {...cardProps} data={data} />);
    // 2 桶 × (前五 + 其他) = 12 段；零值与太薄段不造像素高度，分隔数由几何决定。
    expect(screen.getAllByTestId("usage-trend-bar")).toHaveLength(12);
    expect(screen.getAllByTestId("usage-trend-bar-separator").length).toBeGreaterThan(0);
    expect(screen.queryByTestId("usage-trend-total-edge")).toBeNull();
    const totalBefore = screen.getByTestId("usage-trend-total").textContent;
    collapsed.unmount();

    const expanded = render(<GroupedUsageTrendCard {...cardProps} data={data} expanded />);
    // 2 桶 × 7 组 = 14 段；净总量与折叠一致。
    expect(screen.getAllByTestId("usage-trend-bar")).toHaveLength(14);
    expect(screen.queryByTestId("usage-trend-total-edge")).toBeNull();
    expect(screen.getByTestId("usage-trend-total").textContent).toBe(totalBefore);
    expanded.unmount();
  });

  it("13. 键盘：聚焦首桶、左右/Home/End/Escape；指针与键盘共用提示", () => {
    render(<GroupedUsageTrendCard {...cardProps} data={sevenSeriesTrend()} />);
    const svg = screen.getByTestId("usage-trend-svg");
    expect(svg).toHaveAttribute("tabindex", "0");
    expect(svg).toHaveAttribute("aria-label", tf("usage.trend.chartAria"));

    fireEvent.focus(svg);
    expect(screen.getByTestId("usage-trend-tooltip")).toHaveTextContent("2026-10-14");
    fireEvent.keyDown(svg, { key: "ArrowRight" });
    expect(screen.getByTestId("usage-trend-tooltip")).toHaveTextContent("2026-10-15");
    fireEvent.keyDown(svg, { key: "Home" });
    expect(screen.getByTestId("usage-trend-tooltip")).toHaveTextContent("2026-10-14");
    fireEvent.keyDown(svg, { key: "End" });
    expect(screen.getByTestId("usage-trend-tooltip")).toHaveTextContent("2026-10-15");
    const tip = screen.getByTestId("usage-trend-tooltip");
    expect(tip).toHaveAttribute("tabindex", "0");
    // 长提示可 Tab 聚焦并用键盘滚动（聚焦提示不得把提示关掉）；提示自身也可 Escape 关闭
    fireEvent.focus(tip);
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();
    fireEvent.keyDown(tip, { key: "Escape" });
    expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull();
    fireEvent.focus(svg);
    expect(screen.getByTestId("usage-trend-tooltip")).toBeTruthy();
    fireEvent.keyDown(svg, { key: "Escape" });
    expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull();
    cleanup();
  });

  it("14. 指针进入同一桶提示；空态/未量到不画线；错误可重试", () => {
    render(<GroupedUsageTrendCard {...cardProps} data={sevenSeriesTrend()} />);
    fireEvent.pointerEnter(screen.getAllByTestId("usage-trend-hit")[1]);
    expect(screen.getByTestId("usage-trend-tooltip")).toHaveTextContent("2026-10-15");
    cleanup();

    render(
      <GroupedUsageTrendCard
        {...cardProps}
        data={trendOf(["2026-10-15"], [series("a", [0])], { granularity: "day" })}
      />
    );
    expect(screen.getByTestId("usage-trend-empty")).toHaveTextContent(tf("usage.empty"));
    expect(screen.queryByTestId("usage-trend-svg")).toBeNull();
    expect(screen.queryByTestId("usage-trend-total-edge")).toBeNull();
    cleanup();

    const onRetry = vi.fn();
    render(
      <GroupedUsageTrendCard
        {...cardProps}
        data={undefined}
        errorMessage="boom"
        onRetry={onRetry}
      />
    );
    expect(screen.getByTestId("usage-trend-error")).toHaveTextContent("boom");
    fireEvent.click(screen.getByText("重试"));
    expect(onRetry).toHaveBeenCalledTimes(1);
    cleanup();
  });
});

it("模型趋势与分布采用显式名称，悬浮证据保留所有原始模型", () => {
  const named = series("named", [90, 20], {
    displayProvider: "OpenAI",
    channelKind: "provider",
    modelId: null,
    modelIds: ["model-high", "model-low"],
    displayModelName: "Family",
  });
  expect(groupedSeriesName(named, "model", tf)).toBe("OpenAI / Family");
  const display = groupDisplayName(named, "model", tf);
  expect(display.text).toBe("OpenAI / Family");
  expect(display.full).toContain("model-high, model-low");
});
