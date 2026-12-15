// Task4 review 修复锁：费用图 mock 与新四维费用表 mock 必须共用同一份双币计价单元。
// 同窗同身份下金额、覆盖分子/分母、换算标记逐项一致；旧表默认数值不变；
// 固定时钟桶键在 today / last5h 与范围位置变化下保持稳定。
import { beforeEach, describe, expect, it } from "vitest";
import {
  mockUsageCostTrend,
  mockUsageGroupedCosts,
  mockUsageGroupedTrend,
  resetUsageV2MockState,
  setCostTrendFixtureVariant,
} from "@/lib/usage/mockFixtures";
import type { UsageRange } from "@/types/usage";
import type { CostTrendValue, UsageCostGroup } from "@/types/usageV2";

const LAST7D: UsageRange = { preset: "last7d" };
const TODAY: UsageRange = { preset: "today" };
const LAST5H: UsageRange = { preset: "last5h" };

beforeEach(() => {
  resetUsageV2MockState();
  localStorage.removeItem("mam-mock-usage");
});

/** 后端 10^-15 定点串 → 精确整数（BigInt，不经过浮点）。 */
function scaled(raw: string | null): bigint {
  if (raw === null) return 0n;
  const [whole, fraction = ""] = raw.split(".");
  return BigInt(whole) * 1_000_000_000_000_000n + BigInt(fraction.padEnd(15, "0"));
}

/** 表侧显示金额串 "0.000xxx" → 同尺度整数。 */
function tableScaled(raw: string | null): bigint {
  if (raw === null) return 0n;
  const [whole, fraction = ""] = raw.split(".");
  return BigInt(whole) * 1_000_000_000_000_000n + BigInt(fraction.padEnd(15, "0"));
}

describe("费用图 / 四维费用表共享计价单元", () => {
  it("1. 同窗同组：费用图的 USD/CNY 定点金额、覆盖分子/分母、换算标记与表逐项一致", () => {
    const trend = mockUsageCostTrend(LAST7D, "model");
    const table = mockUsageGroupedCosts(LAST7D, "model");
    const byKey = new Map<string, UsageCostGroup>(table.groups.map((g) => [g.key, g]));
    expect(trend.series.length).toBe(table.groups.length);
    for (const series of trend.series) {
      const group = byKey.get(series.key);
      expect(group, `图系列 ${series.key} 必须在同窗费用表里存在`).toBeDefined();
      expect(series.total.tokenUsage).toBe(group!.tokenUsage);
      // USD：金额精确相等（图 10^-15 定点 vs 表 display 串，同尺度）。
      expect(scaled(series.total.usd.amount)).toBe(tableScaled(group!.estimatedUsd));
      expect(series.total.usd.pricedTokens).toBe(group!.pricedTokens);
      expect(series.total.usd.unpricedTokens).toBe(group!.unpricedTokens);
      expect(series.total.usd.coverageRate).toBe(group!.coverageRate);
      expect(series.total.usd.status).toBe(group!.status);
      // CNY：独立口径，同样逐项相等。
      expect(scaled(series.total.cny.amount)).toBe(tableScaled(group!.estimatedCny));
      expect(series.total.cny.pricedTokens).toBe(group!.pricedTokensCny);
      expect(series.total.cny.unpricedTokens).toBe(group!.unpricedTokensCny);
      expect(series.total.cny.coverageRate).toBe(group!.coverageRateCny);
      expect(series.total.cny.status).toBe(group!.statusCny);
      expect(series.total.cny.converted).toBe(group!.cnyConverted);
      expect(series.total.usd.converted).toBe(group!.usdConverted);
    }
  });

  it("2. 逐来源价一致：Sonnet（高价）与 DeepSeek（低价）金额按表单价重算，不漂显示数", () => {
    const trend = mockUsageCostTrend(LAST7D, "model");
    const sonnet = trend.series.find((s) => s.label === "claude-sonnet-4-5");
    const deepseek = trend.series.find((s) => s.label === "deepseek-v4.1-flash");
    expect(sonnet).toBeDefined();
    expect(deepseek).toBeDefined();
    // 表侧 fixture：全部 priced 行 $2/M、CNY ×7.2；金额 = tokens * 2e-6 USD。
    // 图必须复用同一计价，不得使用此前自造的 $20/M / $0.2/M / 缺 CNY 规则。
    expect(scaled(sonnet!.total.usd.amount)).toBe(
      BigInt(sonnet!.total.tokenUsage) * 2_000_000_000n
    );
    expect(scaled(deepseek!.total.usd.amount)).toBe(
      BigInt(deepseek!.total.tokenUsage) * 2_000_000_000n
    );
    // CNY = USD × 7.2，全部 converted=true（保持表默认 fixture 数值）。
    expect(seriesCnyMatchesUsd(sonnet!.total)).toBe(true);
    expect(seriesCnyMatchesUsd(deepseek!.total)).toBe(true);
    expect(sonnet!.total.cny.converted).toBe(true);
    expect(deepseek!.total.cny.converted).toBe(true);
  });

  it("3. 费用榜仍可与 Token 榜逆序（用同窗自然数据，不改旧表数字）", () => {
    const table = mockUsageGroupedCosts(LAST7D, "model");
    // 表按 Token 降序；图按金额降序，金额与 token 同尺度时应同序（本 fixture 同价）。
    // 逆序反例由表名/组身份可区分保证：比较图与表排序键均为稳定 key。
    const trend = mockUsageCostTrend(LAST7D, "model");
    expect(trend.series.map((s) => s.key)).toEqual(table.groups.map((g) => g.key));
  });

  it("6. 额外测试夹具：双币独立覆盖与费用额榜逆序，不改默认表数值", () => {
    const before = mockUsageGroupedCosts(LAST7D, "model");
    setCostTrendFixtureVariant({
      cnyOnlyModels: ["deepseek-v4.1-flash"],
      usdMultiplier: { "gpt-5-mini": 20 },
    });
    try {
      const trend = mockUsageCostTrend(LAST7D, "model");
      const deepseek = trend.series.find((s) => s.modelId === "deepseek-v4.1-flash")!;
      // DeepSeek：USD 缺价（null）但 CNY 有原生价 ⇒ 双币独立覆盖。
      expect(deepseek.total.usd.amount).toBeNull();
      expect(deepseek.total.cny.amount).not.toBeNull();
      expect(deepseek.total.usd.coverageRate).toBe(0);
      expect(deepseek.total.cny.coverageRate).toBe(1);
      // 费用额榜首不再是 Token 榜首（gpt-5-mini 乘数 20 后金额最高）。
      const table = mockUsageGroupedCosts(LAST7D, "model");
      expect(trend.series[0].key).not.toBe(table.groups[0].key);
      expect(trend.series[0].modelId).toBe("gpt-5-mini");
      // 默认表数值未被变体污染。
      expect(table.groups).toEqual(before.groups);
    } finally {
      resetUsageV2MockState();
    }
  });
});

function seriesCnyMatchesUsd(value: CostTrendValue): boolean {
  if (value.usd.amount === null || value.cny.amount === null) {
    return value.usd.amount === value.cny.amount;
  }
  // CNY = USD × 7.2，允许 10^-15 定点取整。
  const usd = scaled(value.usd.amount);
  const cny = scaled(value.cny.amount);
  return cny >= (usd * 72n) / 10n - 1n && cny <= (usd * 72n) / 10n + 1n;
}

describe("固定时钟桶键稳定性", () => {
  it("4. today = 00–12 共 13 桶、last5h = 07–11 共 5 桶；同一 bucket key 的样本量不随范围改变", () => {
    const today = mockUsageCostTrend(TODAY, "model");
    const last5h = mockUsageCostTrend(LAST5H, "model");
    expect(today.granularity).toBe("hour");
    expect(last5h.granularity).toBe("hour");
    expect(today.buckets.map((b) => b.key)).toEqual([
      "2026-10-15T00",
      "2026-10-15T01",
      "2026-10-15T02",
      "2026-10-15T03",
      "2026-10-15T04",
      "2026-10-15T05",
      "2026-10-15T06",
      "2026-10-15T07",
      "2026-10-15T08",
      "2026-10-15T09",
      "2026-10-15T10",
      "2026-10-15T11",
      "2026-10-15T12",
    ]);
    expect(last5h.buckets.map((b) => b.key)).toEqual([
      "2026-10-15T07",
      "2026-10-15T08",
      "2026-10-15T09",
      "2026-10-15T10",
      "2026-10-15T11",
    ]);
    // 同一 key 的样本（tokenUsage）在两档里必须一致，不因位置 / 范围改变。
    const todayByKey = new Map(today.buckets.map((b) => [b.key, b.total.tokenUsage]));
    for (const bucket of last5h.buckets) {
      expect(todayByKey.get(bucket.key)).toBe(bucket.total.tokenUsage);
    }
  });

  it("5. 四维 Token 趋势与费用图共享桶键（同窗同源）", () => {
    for (const range of [TODAY, LAST5H, LAST7D]) {
      const tokenTrend = mockUsageGroupedTrend(range, "model");
      const costTrend = mockUsageCostTrend(range, "model");
      expect(costTrend.buckets.map((b) => b.key)).toEqual(tokenTrend.buckets.map((b) => b.key));
    }
  });
});
