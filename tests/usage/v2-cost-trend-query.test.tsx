// Task 4 · 费用时序查询 hook（useUsageCostTrendQuery）的独立行为锁。
// 不写 tests/usage/v2-queries.test.tsx（Task 2 可能同时改），本文件只锁新 hook：
//  * queryKey = ["usage","v2","costs","trend",range,view,fallbackRate]；
//  * 只随 range / view / fallbackRate 换键（币种/展开/悬浮不进键）；
//  * 无轮询、enabled 门控、迟到结果不串档、沿 USAGE_KEY / costs 前缀失效；
//  * 读请求绝不触发采集 / 价格刷新 / 联网写库。
import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ReactNode } from "react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { listen } from "@tauri-apps/api/event";
import { tauriInvokeMock } from "../msw/tauriMocks";
import { useUsageCostTrendQuery } from "@/lib/query/queries/usageV2";
import { USAGE_KEY } from "@/lib/query/queries/usage";
import { mockUsageCostTrend, resetUsageV2MockState } from "@/lib/usage/mockFixtures";
import type { UsageRange } from "@/types/usage";
import type { CostTrendView } from "@/types/usageV2";

const LAST7D: UsageRange = { preset: "last7d" };
const TODAY: UsageRange = { preset: "today" };

function createWrapper(
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
) {
  return {
    client,
    wrapper: ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    ),
  };
}

function invokedCommands(): string[] {
  return tauriInvokeMock.mock.calls.map(([cmd]) => cmd);
}

beforeEach(() => {
  tauriInvokeMock.mockClear();
  resetUsageV2MockState();
});

afterEach(() => {
  vi.mocked(listen).mockReset();
  vi.mocked(listen).mockResolvedValue(() => {});
});

describe("Task 4 费用时序查询 hook", () => {
  it("1. queryKey 形状固定：只在末位带 fallbackRate，view 进键，无轮询、不采集", async () => {
    const { client, wrapper } = createWrapper();
    const { result } = renderHook(
      () => ({
        model: useUsageCostTrendQuery(LAST7D, "model", "7.2"),
        tool: useUsageCostTrendQuery(LAST7D, "billingProfile", "7.2"),
        total: useUsageCostTrendQuery(LAST7D, "total", "7.2"),
        defaultRate: useUsageCostTrendQuery(LAST7D, "model", ""),
        today: useUsageCostTrendQuery(TODAY, "model", "7.2"),
      }),
      { wrapper }
    );
    await waitFor(() => expect(result.current.model.isSuccess).toBe(true));
    await waitFor(() => expect(result.current.total.isSuccess).toBe(true));

    const keys = client
      .getQueryCache()
      .getAll()
      .map((query) => query.queryKey);
    expect(keys).toContainEqual(["usage", "v2", "costs", "trend", LAST7D, "model", "7.2"]);
    expect(keys).toContainEqual(["usage", "v2", "costs", "trend", LAST7D, "billingProfile", "7.2"]);
    expect(keys).toContainEqual(["usage", "v2", "costs", "trend", LAST7D, "total", "7.2"]);
    expect(keys).toContainEqual(["usage", "v2", "costs", "trend", LAST7D, "model", ""]);
    expect(keys).toContainEqual(["usage", "v2", "costs", "trend", TODAY, "model", "7.2"]);
    expect(new Set(keys.map((k) => JSON.stringify(k))).size).toBe(5);
    // 位于旧费用失效前缀之下（价格事件与费用失效一并刷新）。
    expect(keys.every((key) => key[0] === "usage" && key[1] === "v2" && key[2] === "costs")).toBe(
      true
    );
    expect(
      client
        .getQueryCache()
        .getAll()
        .every((query) => query.options.refetchInterval === false)
    ).toBe(true);

    const calls = invokedCommands().filter((cmd) => cmd === "usage_cost_trend");
    expect(calls).toHaveLength(5);
    const args = tauriInvokeMock.mock.calls.find(([cmd]) => cmd === "usage_cost_trend")?.[1] as {
      range?: unknown;
      view?: CostTrendView;
      fallbackRate?: string;
    };
    expect(Object.keys(args).sort()).toEqual(["fallbackRate", "range", "view"]);
    expect(invokedCommands()).not.toContain("usage_collect");
    expect(invokedCommands()).not.toContain("usage_pricing_refresh");
    expect(invokedCommands()).not.toContain("usage_cost_export_csv");
  });

  it("2. 同一 range/view/fallbackRate 共享缓存：悬浮/展开/再渲染不换键不重查", async () => {
    const { client, wrapper } = createWrapper();
    const { result, rerender } = renderHook(
      ({ hover, expanded }: { hover: number | null; expanded: boolean }) => ({
        trend: useUsageCostTrendQuery(LAST7D, "model", "7.2"),
        hover,
        expanded,
      }),
      { wrapper, initialProps: { hover: null, expanded: false } }
    );
    await waitFor(() => expect(result.current.trend.isSuccess).toBe(true));
    rerender({ hover: 3, expanded: true });
    await act(async () => {
      await Promise.resolve();
    });

    expect(invokedCommands().filter((cmd) => cmd === "usage_cost_trend")).toHaveLength(1);
    expect(client.getQueryCache().getAll()).toHaveLength(1);
  });

  it("3. enabled:false 隐藏不发请求；切回 active 才查，迟到旧档不串新档", async () => {
    const { client, wrapper } = createWrapper();
    const { result, rerender } = renderHook(
      ({ active, view }: { active: boolean; view: CostTrendView }) =>
        useUsageCostTrendQuery(LAST7D, view, "7.2", { enabled: active }),
      { wrapper, initialProps: { active: false, view: "model" as CostTrendView } }
    );
    expect(result.current.fetchStatus).toBe("idle");
    expect(invokedCommands()).toHaveLength(0);

    rerender({ active: true, view: "model" });
    await waitFor(() => expect(result.current.isSuccess).toBe(true));
    expect(invokedCommands().filter((cmd) => cmd === "usage_cost_trend")).toHaveLength(1);

    // 切 view = 换键；旧 view 的缓存不会被新 view 顶掉（迟到结果不串档）。
    rerender({ active: true, view: "total" });
    await waitFor(() => expect(result.current.isSuccess).toBe(true));
    expect(invokedCommands().filter((cmd) => cmd === "usage_cost_trend")).toHaveLength(2);
    expect(
      client.getQueryState(["usage", "v2", "costs", "trend", LAST7D, "model", "7.2"])
    ).toBeDefined();
    expect(
      client.getQueryState(["usage", "v2", "costs", "trend", LAST7D, "total", "7.2"])
    ).toBeDefined();
    expect(result.current.data?.view).toBe("total");
  });

  it("4. 沿 USAGE_KEY 与 costs 前缀失效；空键缓存可证前缀覆盖，无采集/联网", async () => {
    const cache = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const key = ["usage", "v2", "costs", "trend", LAST7D, "model", "7.2"];
    cache.setQueryData(key, {});
    await cache.invalidateQueries({ queryKey: USAGE_KEY });
    expect(cache.getQueryState(key)?.isInvalidated).toBe(true);

    const priceCache = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    priceCache.setQueryData(key, {});
    await priceCache.invalidateQueries({ queryKey: ["usage", "v2", "costs"] });
    expect(priceCache.getQueryState(key)?.isInvalidated).toBe(true);

    // fixture 形状：四视图、双币、桶/系列对齐，无会话正文或路径。
    for (const view of ["billingProfile", "model", "tool", "total"] as const) {
      const trend = mockUsageCostTrend(LAST7D, view);
      expect(trend.view).toBe(view);
      expect(trend.buckets.length).toBeGreaterThan(0);
      // total 视图不分组（无系列）；其余三维至少一组。
      if (view === "total") {
        expect(trend.series).toHaveLength(0);
      } else {
        expect(trend.series.length).toBeGreaterThan(0);
      }
      for (const series of trend.series) {
        expect(series.values).toHaveLength(trend.buckets.length);
      }
    }
    expect(invokedCommands()).not.toContain("usage_collect");
  });
});
