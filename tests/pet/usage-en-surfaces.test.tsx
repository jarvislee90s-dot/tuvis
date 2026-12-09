// issue #160 · en locale 用量面断言：英文界面零中文单位。
// 纪律（同 usage-minibar.test.tsx 文件头）：jsdom 下 i18n detector 默认读 en-US ⇒ en 是默认前置；
// 仍显式 changeLanguage("en") 钉死，防执行环境差异（Nit③）。
// 夹具 = mockUsageDashboard（同源纪律）：四桶汇总 82.71K–1.95M，全 ≥1K（P2-4）。
// 2026-12-09 Task 5：补三卡英文面（分布/费用维度按钮、表头、展开文案、未知项目）零中文断言。
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeAll, describe, expect, it } from "vitest";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import i18n from "@/i18n";
import { UsageMiniBarView } from "@/components/pet/UsageMiniBar";
import { UsageDistributionCard } from "@/components/usage/UsageDistributionCard";
import { GroupedCostTable } from "@/components/usage/UsageCostTable";
import { UsageCostCard } from "@/components/usage/UsageCostCard";
import { UsageSummary } from "@/components/usage/UsageSummary";
import { UsageWorkSummary } from "@/components/usage/UsageWorkSummary";
import { mockUsageDashboard, mockUsageGroupedCosts } from "@/lib/usage/mockFixtures";
import { fmtTokens } from "@/lib/usage/format";
import { tauriInvokeMock } from "../msw/tauriMocks";
import type { DistributionRow } from "@/types/usageV2";

const tf = i18n.t.bind(i18n);
const DASH = mockUsageDashboard({ preset: "today" }, "tool");

beforeAll(async () => {
  await i18n.changeLanguage("en");
});
afterEach(cleanup);

describe("en locale 用量面（issue #160 目标 4）", () => {
  it("浮窗迷你条：K/M/B 单位，零中文单位", () => {
    const { container } = render(
      <UsageMiniBarView
        status="ready"
        dash={DASH}
        scale={1}
        mode="hover"
        onDetail={() => {}}
        t={tf}
      />
    );
    const text = container.textContent ?? "";
    expect(text).toContain("New input"); // 行① 新增输入（requestTotal 1,954,268；行③标签同词根）
    expect(text).toContain("1.95M"); // 行① 新增输入（requestTotal 1,954,268）
    expect(text).toContain("1.32M"); // 行② 缓存命中（cacheRead 1,318,123）
    expect(text).toContain("Output"); // 行② 输出（output 82,713）
    expect(text).toContain("82.71K"); // 行② 输出（output 82,713）
    expect(text).toContain("1.25M"); // 行③ 分工具首行（claude 1,246,567）
    expect(text).not.toMatch(/万|亿|分钟|秒|毫秒/);
  });

  it("首屏汇总：四桶 K/M 缩写 + 2026-10-20 统一计量文案（New input / Output），零中文单位", () => {
    const { container } = render(<UsageSummary dash={DASH} retentionDays={30} t={tf} />);
    const text = container.textContent ?? "";
    expect(text).toContain("New input"); // 新增输入
    expect(text).toContain("1.95M"); // 新增输入
    expect(text).toContain("1.32M"); // 缓存命中
    expect(text).toContain(
      fmtTokens(DASH.totals.requestTotal - DASH.totalsBuckets.cacheRead, "en")
    ); // 未缓存命中输入 = requestTotal - cacheRead
    expect(text).toContain("Output"); // 输出
    expect(text).toContain("82.71K"); // 输出
    // 2026-10-20 Task 8：「缓存写入（解释）」整块删除——en 面同样不再有 details 块
    expect(container.querySelector("details")).toBeNull();
    // V2 已删除「用户输入(估)」行：userEst 不再出现在总览
    expect(text).not.toContain("18.02K");
    expect(text).not.toMatch(/万|亿|分钟|秒|毫秒/);
  });

  it("工作小结：min/s/ms，零中文时长单位", () => {
    const { container } = render(
      <UsageWorkSummary work={DASH.workSummary} availability={DASH.availability} t={tf} />
    );
    const text = container.textContent ?? "";
    expect(text).toContain("31.1 min"); // 耗时第一（topToolMs 1,864,000）
    expect(text).toContain("79 ms"); // 平均耗时（toolAvgMs 79）
    expect(text).toContain("838.5 min"); // zcode 最长单 turn（max 50,311,958）
    expect(text).not.toMatch(/万|亿|分钟|秒|毫秒/);
  });

  it("分布卡：四维按钮/表头/未知项目全英文，零中文文案", () => {
    const rows: DistributionRow[] = [
      {
        key: "project:",
        label: "",
        sourceIds: ["codex"],
        billingProfileId: null,
        attributionKind: "unknown",
        buckets: { inputFresh: 100, cacheRead: 0, cacheWrite: 0, output: 0 },
        metrics: { requestTotal: 100, cacheHitRate: 0.5, userEst: null, requests: 1 },
        channelKey: null,
        channelKind: null,
        displayProvider: null,
        observedProvider: null,
        observedProviders: [],
        hasEmptyProvider: false,
        modelId: null,
      },
    ];
    const { container } = render(
      <UsageDistributionCard
        rows={rows}
        groupBy="project"
        onGroupByChange={() => {}}
        expanded={false}
        onExpandedChange={() => {}}
        t={tf}
      />
    );
    const text = container.textContent ?? "";
    expect(text).toContain("By model");
    expect(text).toContain("By tool");
    expect(text).toContain("By channel");
    expect(text).toContain("By project");
    expect(text).toContain("Unknown project");
    expect(text).not.toMatch(/按模型|按工具|按渠道|按项目|未知项目/);
  });

  it("分费用表：维度表头/分组名走英文，缺价行英文未估价，零中文", () => {
    const grouped = mockUsageGroupedCosts({ preset: "last7d" }, "model");
    const { container } = render(
      <GroupedCostTable t={tf} groupBy="model" groups={grouped.groups} />
    );
    const text = container.textContent ?? "";
    expect(text).toContain("Model");
    expect(text).toContain("Estimate");
    expect(text).toContain("Total tokens");
    expect(text).toContain("(unpriced)");
    expect(text).not.toMatch(/模型|估价|总 Token|未估价|缓存命中率|计费详情/);
  });

  it("费用卡：维度按钮与卡头摘要英文，零中文文案", async () => {
    tauriInvokeMock.mockImplementation((cmd: string) =>
      cmd === "usage_grouped_costs"
        ? Promise.resolve(mockUsageGroupedCosts({ preset: "last7d" }, "billingProfile"))
        : cmd === "usage_pricing_get"
          ? Promise.resolve(mockUsageGroupedCosts({ preset: "last7d" }, "billingProfile").pricing)
          : Promise.resolve()
    );
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const { container } = render(
      <QueryClientProvider client={client}>
        <UsageCostCard range={{ preset: "last7d" }} open onOpenChange={() => {}} t={tf} />
      </QueryClientProvider>
    );
    await screen.findByTestId("usage-cost-body");
    const text = container.textContent ?? "";
    expect(text).toContain("By channel");
    expect(text).toContain("By model");
    expect(text).toContain("All");
    expect(text).toContain("Cost trend");
    expect(text).toContain("API equivalent cost");
    expect(text).not.toMatch(/按渠道|按模型|全部|费用趋势|API 等效费用/);
  });
});
