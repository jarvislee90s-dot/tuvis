// Task2 scoped fix · 「全部」单线趋势卡专属回归：
//  * 卡头第二行 = 已有模式说明（不渲染旧环比，不重复 sr-only 数值）；
//  * 负值面积闭合到 y(0)，不是绘图区底边；
//  * 提示按容器实宽翻边/夹紧，键盘与指针共用，窄窗不溢出；
//  * hasMeasuredTokens 区分「实际净零」与「未测量」；缺省旧响应沿用非零逻辑；
//  * 小量程 Token 轴步长至少 1；真实单线键盘 / 日档文本。
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeAll, afterEach, describe, expect, it, vi } from "vitest";
import i18n from "@/i18n";
import { GroupedUsageTrendCard } from "@/components/usage/UsageTrendCard";
import type { GroupedTrendSeries, UsageGroupedTrend } from "@/types/usageV2";

const tf = i18n.t.bind(i18n);

beforeAll(async () => {
  await i18n.changeLanguage("zh");
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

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
    modelId: key,
    totalTokens: values.reduce((a, b) => a + b, 0),
    values,
    ...extra,
  };
}

function trend(
  keys: string[],
  seriesList: GroupedTrendSeries[],
  granularity: "hour" | "day" = "day"
): UsageGroupedTrend {
  const buckets = keys.map((key, index) => ({
    key,
    label: granularity === "hour" ? `${key.slice(11)}:00` : key,
    totalTokens: seriesList.reduce((sum, s) => sum + (s.values[index] ?? 0), 0),
  }));
  return {
    groupBy: "model",
    granularity,
    buckets,
    series: seriesList,
    totalTokens: buckets.reduce((sum, b) => sum + b.totalTokens, 0),
    previousTotalTokens: null,
  };
}

const cardProps = {
  groupBy: "total" as const,
  onGroupByChange: vi.fn(),
  mode: "stacked" as const,
  onModeChange: vi.fn(),
  expanded: false,
  onExpandedChange: vi.fn(),
  loading: false,
  busy: false,
  title: "用量趋势",
  loadingLabel: "加载中",
  emptyLabel: "暂无数据",
  t: tf,
};

describe("Task2 scoped fix · 全部单线卡", () => {
  it("S1. 卡头第一行峰值/合计、第二行已有模式说明；无旧环比、无 sr-only 重复", () => {
    render(
      <GroupedUsageTrendCard {...cardProps} data={trend(["2026-10-14"], [series("a", [8])])} />
    );
    const summary = screen.getByTestId("usage-trend-summary");
    expect(summary).toHaveTextContent("峰值");
    expect(summary).toHaveTextContent("区间合计");
    expect(screen.getByTestId("usage-trend-peak")).toHaveTextContent("峰值");
    expect(screen.getByTestId("usage-trend-total")).toHaveTextContent("区间合计");
    // 第二行用已有说明文案（不新造文案、不显示旧环比）
    const note = screen.getByTestId("usage-trend-axis-note");
    expect(note).toHaveTextContent(tf("usage.trend.descTotal"));
    expect(note.closest('[data-slot="card-header"]')).toBeTruthy();
    expect(screen.queryByTestId("usage-trend-compare")).toBeNull();
    // 数值只出现一次：summary 文本内 peak/total 文本各一次，没有 sr-only 副本
    expect(summary.querySelectorAll(".sr-only")).toHaveLength(0);
    expect(summary.textContent?.match(/峰值/g)).toHaveLength(1);
    expect(summary.textContent?.match(/区间合计/g)).toHaveLength(1);
    // 正文不再重复一行说明
    expect(screen.getAllByTestId("usage-trend-axis-note")).toHaveLength(1);
  });

  it("S2. 全负桶：淡填充闭合到 y(0)，不落绘图区底边", () => {
    render(
      <GroupedUsageTrendCard
        {...cardProps}
        data={trend(["2026-10-14", "2026-10-15"], [series("a", [-4, -3])])}
      />
    );
    const area = screen.getByTestId("usage-trend-area").getAttribute("d") ?? "";
    // 负值时零轴在绘图区顶部（y=10），底边为 180；面积必须闭合到 10。
    expect(area).toMatch(/L [\d.-]+ 10 L [\d.-]+ 10 Z$/);
    expect(area).not.toContain("180");
  });

  it("S3. 提示按容器实宽翻边/夹紧：右锚点左翻，窄窗不溢出", async () => {
    // jsdom 量不到布局、ResizeObserver 替身不回调：以真实 getBoundingClientRect 提供容器宽度。
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({
      width: 300,
    } as DOMRect);
    render(
      <GroupedUsageTrendCard
        {...cardProps}
        data={trend(["2026-10-14", "2026-10-15", "2026-10-16"], [series("a", [2, 3, 4])])}
      />
    );
    await waitFor(() => expect(screen.getAllByTestId("usage-trend-hit")).toHaveLength(3));

    const hits = screen.getAllByTestId("usage-trend-hit");
    fireEvent.pointerEnter(hits[hits.length - 1]);
    const tip = screen.getByTestId("usage-trend-tooltip");
    expect(tip.style.transform).toBe("translateX(-100%)");
    const right = parseFloat(tip.style.left);
    expect(right).toBeGreaterThan(0);
    expect(right).toBeLessThanOrEqual(300);

    // 窄窗：夹紧后可视左右缘仍在容器内（留 8px 边距）
    // 重新挂载以触发挂载期 useLayoutEffect 的实测（ResizeObserver 替身不回调）。
    cleanup();
    vi.restoreAllMocks();
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({
      width: 120,
    } as DOMRect);
    render(
      <GroupedUsageTrendCard
        {...cardProps}
        data={trend(["2026-10-14", "2026-10-15", "2026-10-16"], [series("a", [2, 3, 4])])}
      />
    );
    fireEvent.pointerEnter(screen.getAllByTestId("usage-trend-hit")[0]);
    const narrow = screen.getByTestId("usage-trend-tooltip");
    const anchor = parseFloat(narrow.style.left);
    const width = parseFloat(narrow.style.maxWidth);
    const flipped = narrow.style.transform === "translateX(-100%)";
    const visualLeft = flipped ? anchor - width : anchor;
    const visualRight = flipped ? anchor : anchor + width;
    expect(visualLeft).toBeGreaterThanOrEqual(8);
    expect(visualRight).toBeLessThanOrEqual(120 - 8);
  });

  it("S4. 真实单线键盘与日档文本：左右/Home/End/Escape，提示完整日期", () => {
    render(
      <GroupedUsageTrendCard
        {...cardProps}
        data={trend(["2026-10-14", "2026-10-15"], [series("a", [2, 3])])}
      />
    );
    const svg = screen.getByTestId("usage-trend-svg");
    expect(svg).toHaveAttribute("tabindex", "0");
    fireEvent.focus(svg);
    expect(screen.getByTestId("usage-trend-tooltip")).toHaveTextContent("2026-10-14");
    fireEvent.keyDown(svg, { key: "ArrowRight" });
    expect(screen.getByTestId("usage-trend-tooltip")).toHaveTextContent("2026-10-15");
    fireEvent.keyDown(svg, { key: "Home" });
    expect(screen.getByTestId("usage-trend-tooltip")).toHaveTextContent("2026-10-14");
    fireEvent.keyDown(svg, { key: "End" });
    expect(screen.getByTestId("usage-trend-tooltip")).toHaveTextContent("2026-10-15");
    const tip = screen.getByTestId("usage-trend-tooltip");
    tip.focus();
    fireEvent.keyDown(tip, { key: "Escape" });
    expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull();
    expect(document.activeElement).toBe(svg);
    expect(screen.queryByTestId("usage-trend-tooltip")).toBeNull();
  });

  it("S5. hasMeasuredTokens 区分净零与未测量；缺省旧响应沿用非零逻辑", () => {
    const zero = trend(["2026-10-14"], [series("a", [0])]);
    // 明确未测量 ⇒ 空态
    const unmeasured = render(
      <GroupedUsageTrendCard {...cardProps} data={{ ...zero, hasMeasuredTokens: false }} />
    );
    expect(screen.getByTestId("usage-trend-empty")).toBeTruthy();
    expect(screen.queryByTestId("usage-trend-svg")).toBeNull();
    unmeasured.unmount();

    // 明确有实测但净额相抵为 0 ⇒ 仍画总线
    const measured = render(
      <GroupedUsageTrendCard {...cardProps} data={{ ...zero, hasMeasuredTokens: true }} />
    );
    expect(screen.getByTestId("usage-trend-svg")).toBeTruthy();
    expect(screen.getByTestId("usage-trend-line")).toBeTruthy();
    expect(screen.queryByTestId("usage-trend-empty")).toBeNull();
    expect(screen.getByTestId("usage-trend-summary")).toHaveTextContent("区间合计 0");
    measured.unmount();

    // 旧响应（字段缺省）仍按非零逻辑 ⇒ 空态
    render(<GroupedUsageTrendCard {...cardProps} data={zero} />);
    expect(screen.getByTestId("usage-trend-empty")).toBeTruthy();
    expect(screen.queryByTestId("usage-trend-svg")).toBeNull();
  });

  it("S6. 小量程 Token 轴步长至少 1（不出现小数刻度）", () => {
    render(
      <GroupedUsageTrendCard
        {...cardProps}
        data={trend(["2026-10-14", "2026-10-15"], [series("a", [0.2, 0.5])])}
      />
    );
    const labels = screen
      .getAllByTestId("usage-trend-axis-value")
      .map((el) => el.textContent ?? "");
    expect(labels.length).toBeGreaterThan(0);
    for (const label of labels) expect(label).toMatch(/^-?\d+$/);
    const nums = labels.map(Number).sort((a, b) => a - b);
    for (let i = 1; i < nums.length; i += 1)
      expect(nums[i] - nums[i - 1]).toBeGreaterThanOrEqual(1);
  });
});
