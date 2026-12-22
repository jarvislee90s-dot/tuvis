// Task 15/16 · 费用组织纯函数 + 金额格式 + 费用卡组件。
// 2026-10-20 计划 Task 7：行级断言移至 `v2-cost-table.test.tsx`（单表 + 展开小表）；
// 本文件保留组织纯层 / 金额纯层 / 卡壳（加载、错误、折叠、Top5、维度与币种切换、管理入口）。
//
// 2026-12-09 Task 5：D 卡从旧 `usage_costs` 平铺行改为四维分组（`usage_grouped_costs`），
// 组行按「窗口 Token + 稳定 key」取前五，组内保留原计价明细。旧「按渠道/按模型」视图
// 切换由四维按钮替代；旧行组织纯层（`organizeCosts`）仍被固定分享/旧测试使用，保持不变。
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeAll, describe, expect, it, vi } from "vitest";
import { useState, type ReactNode } from "react";
import { listen } from "@tauri-apps/api/event";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import i18n from "@/i18n";
import { formatUsd } from "@/lib/usage/costFormat";
import { costChannelLabel, costGroupsView, organizeCosts } from "@/lib/usage/costRows";
import { UsageCostCard } from "@/components/usage/UsageCostCard";
import { mockPricingStatus } from "@/lib/usage/mockFixtures";
import { tauriInvokeMock } from "../msw/tauriMocks";
import type { UsageRange } from "@/types/usage";
import type {
  BillingConfig,
  CostRow,
  DistributionGroup,
  PricingStatus,
  UsageCostGroup,
  UsageGroupedCosts,
} from "@/types/usageV2";

const tf = i18n.t.bind(i18n);
const RANGE: UsageRange = { preset: "last7d" };

beforeAll(async () => {
  await i18n.changeLanguage("zh");
});

type Impl = (cmd: string, args?: unknown) => Promise<unknown>;

function override(overrides: Record<string, Impl>) {
  const original = tauriInvokeMock.getMockImplementation() as
    ((cmd: string, args?: unknown) => Promise<unknown>) | undefined;
  tauriInvokeMock.mockImplementation((cmd: string, args?: unknown) =>
    overrides[cmd] ? overrides[cmd](cmd, args) : (original?.(cmd, args) ?? Promise.resolve())
  );
  return () => {
    if (original) tauriInvokeMock.mockImplementation(original);
  };
}

function callsOf(cmd: string): Array<[string, Record<string, unknown> | undefined]> {
  return tauriInvokeMock.mock.calls.filter(([c]) => c === cmd) as Array<
    [string, Record<string, unknown> | undefined]
  >;
}

function wrap(
  children: ReactNode,
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
) {
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

const PROFILES: BillingConfig["profiles"] = [
  { id: "p1", name: "Profile One", kind: "api", note: "", archived: false },
  { id: "p2", name: "Profile Two", kind: "api", note: "", archived: false },
];
const BILLING: BillingConfig = { revision: 0, profiles: PROFILES, rules: [], pricingRules: [] };
const PRICING_FRESH: PricingStatus = {
  enabled: true,
  snapshotId: "snap-1",
  fetchedAt: 1_700_000_000_000,
  stale: false,
  refreshing: false,
  lastError: null,
  fxRate: "7.2",
  fxFetchedAt: 1_700_000_000_000,
  fxSource: "er-api",
  fxFallback: false,
};
const PRICING_STALE: PricingStatus = { ...PRICING_FRESH, stale: true };
const PRICING_EMPTY: PricingStatus = {
  enabled: false,
  snapshotId: null,
  fetchedAt: null,
  stale: true,
  refreshing: false,
  lastError: null,
  fxRate: null,
  fxFetchedAt: null,
  fxSource: null,
  fxFallback: true,
};

function costRow(
  key: string,
  opts: Partial<CostRow> & {
    tokenUsage?: number;
    profileId?: string | null;
    sources?: CostRow["sourceIds"];
    kind?: CostRow["attributionKind"];
    status?: CostRow["status"];
    estimatedUsd?: string | null;
    modelId?: string;
    cacheHitRate?: number | null;
    coverageRate?: number | null;
    reasons?: string[];
  } = {}
): CostRow {
  const tokenUsage = opts.tokenUsage ?? 100;
  const profileId = opts.profileId === undefined ? "p1" : opts.profileId;
  const attributionKind = opts.kind ?? "userAssigned";
  const channelKind =
    opts.channelKind ??
    (profileId !== null
      ? "billingProfile"
      : attributionKind === "ambiguous"
        ? "ambiguous"
        : "unassigned");
  const displayProvider =
    opts.displayProvider === undefined
      ? profileId === null
        ? null
        : (PROFILES.find((profile) => profile.id === profileId)?.name ?? profileId)
      : opts.displayProvider;
  const channelKey =
    opts.channelKey ??
    (profileId !== null
      ? `bp:${profileId}`
      : channelKind === "ambiguous"
        ? "ambiguous"
        : "unassigned");
  return {
    key,
    identity: { sourceId: "codex", observedProvider: null, modelId: opts.modelId ?? "gpt-5" },
    sourceIds: opts.sources ?? ["codex"],
    billingProfileId: profileId,
    attributionKind,
    tokenUsage,
    cacheHitRate: opts.cacheHitRate === undefined ? 0.2 : opts.cacheHitRate,
    estimatedUsd: opts.estimatedUsd === undefined ? "0.1" : opts.estimatedUsd,
    estimatedCny: opts.estimatedCny === undefined ? "0.72" : opts.estimatedCny,
    usdConverted: false,
    cnyConverted: true,
    status: opts.status ?? "priced",
    pricedTokens: tokenUsage,
    unpricedTokens: 0,
    coverageRate: opts.coverageRate === undefined ? 1 : opts.coverageRate,
    statusCny: opts.status ?? "priced",
    pricedTokensCny: tokenUsage,
    unpricedTokensCny: 0,
    coverageRateCny: opts.coverageRate === undefined ? 1 : opts.coverageRate,
    pricingReference: { providerId: "p", modelId: "gpt-5" },
    pricingSnapshotId: "snap",
    pricingBasis: "baseCurrent",
    priceUpdatedAt: 1,
    reasons: opts.reasons ?? [],
    components: { input: null, cacheRead: null, cacheWrite: null, output: null },
    channelKey,
    channelKind,
    displayProvider,
    observedProviders: [],
    hasEmptyProvider: false,
    normalizedModelId: "gpt-5",
    pricingReleaseDate: "2025-08-07",
    priceOverride: false,
    priceRuleKind: "none",
    timeBreakdown: null,
    ...opts,
  };
}

/**
 * 分组费用组夹具：父组字段（Token/金额/状态）与明细行分开给；组 key 保持后端形状
 * （`channel:` / `tool:` / `project:` / `model:` 前缀 + 稳定身份）。
 */
function costGroup(
  key: string,
  opts: Partial<UsageCostGroup> & {
    tokenUsage?: number;
    rows?: CostRow[];
    modelId?: string | null;
    label?: string;
  } = {}
): UsageCostGroup {
  const tokenUsage = opts.tokenUsage ?? 100;
  const rows = opts.rows ?? [costRow(`${key}|detail`, { tokenUsage })];
  return {
    key,
    label: opts.label ?? key,
    sourceIds: ["codex"],
    billingProfileId: null,
    attributionKind: "observed",
    channelKey: "provider:OpenAI",
    channelKind: "alias",
    displayProvider: "OpenAI",
    observedProvider: "openai",
    observedProviders: ["openai"],
    hasEmptyProvider: false,
    modelId: opts.modelId === undefined ? "gpt-5" : opts.modelId,
    tokenUsage,
    cacheHitRate: 0.2,
    estimatedUsd: "0.1",
    estimatedCny: "0.72",
    usdConverted: false,
    cnyConverted: true,
    status: "priced",
    statusCny: "priced",
    pricedTokens: tokenUsage,
    unpricedTokens: 0,
    coverageRate: 1,
    pricedTokensCny: tokenUsage,
    unpricedTokensCny: 0,
    coverageRateCny: 1,
    displayModelName: null,
    rows,
    ...opts,
  };
}

function groupedCostsOf(groups: UsageCostGroup[], pricing: PricingStatus): UsageGroupedCosts {
  return {
    groupBy: "billingProfile",
    groups,
    pricing,
    fxRate: "7.2",
    fxFetchedAt: pricing.fxFetchedAt,
    fxSource: "er-api",
    fxFallback: false,
  };
}

describe("costRows.organizeCosts", () => {
  it("1. 相同模型两个渠道在 channel 布局分开；flat 布局（按模型视图）单组平铺、行渠道名由 costChannelLabel 给", () => {
    const rows = [
      costRow("model:p1:gpt-5", { profileId: "p1", tokenUsage: 200 }),
      costRow("model:p2:gpt-5", { profileId: "p2", tokenUsage: 100 }),
    ];

    const channel = organizeCosts(rows, "channel");
    expect(channel).toHaveLength(2);
    expect(channel.map((g) => g.key).sort()).toEqual(["bp:p1", "bp:p2"]);
    expect(channel.map((g) => g.label).sort()).toEqual(["Profile One", "Profile Two"]);

    // 平铺：直接返回单组（Token 降序）；行名含供应商名由组件层经 costChannelLabel 拼
    const flat = organizeCosts(rows, "flat");
    expect(flat).toHaveLength(1);
    expect(flat[0].rows.map((r) => r.key)).toEqual(["model:p1:gpt-5", "model:p2:gpt-5"]);
    expect(rows.map((r) => costChannelLabel(r)).sort()).toEqual(["Profile One", "Profile Two"]);
  });

  it("2. 未指定/可能混合：各自一个渠道组，标签用 i18n 键（不按工具拆组）", () => {
    const rows = [
      costRow("u1", { profileId: null, sources: ["codex"], kind: "unknown", tokenUsage: 100 }),
      costRow("u2", { profileId: null, sources: ["claude"], kind: "unknown", tokenUsage: 50 }),
      costRow("amb", {
        profileId: null,
        sources: ["zcode"],
        kind: "ambiguous",
        tokenUsage: 25,
      }),
    ];
    const groups = organizeCosts(rows, "channel");
    expect(groups).toHaveLength(2);
    expect(groups.map((g) => g.key).sort()).toEqual(["ambiguous", "unassigned"]);
    // i18n 键交给组件翻译；同渠道不同工具不再拆成两组
    expect(groups.find((g) => g.key === "unassigned")?.label).toBe("usage.label.unassignedChannel");
    expect(groups.find((g) => g.key === "unassigned")?.rows).toHaveLength(2);
    expect(groups.find((g) => g.key === "ambiguous")?.label).toBe("usage.label.ambiguousChannel");
  });

  it("3. channel 模式没有金额小计字段，也不在纯层乘价", () => {
    const rows = [
      costRow("a", { profileId: "p1", tokenUsage: 200, estimatedUsd: "0.5" }),
      costRow("b", { profileId: "p1", tokenUsage: 100, estimatedUsd: "0.25" }),
    ];
    const groups = organizeCosts(rows, "channel");
    expect(groups).toHaveLength(1);
    expect(Object.keys(groups[0]).sort()).toEqual(["key", "label", "rows"]);
    expect(groups[0].rows).toHaveLength(2);
    // 行金额原样保留；组织项没有 total/subtotal
    expect(groups[0].rows.map((r) => r.estimatedUsd)).toEqual(["0.5", "0.25"]);
    expect("totalUsd" in groups[0]).toBe(false);
    expect("estimatedUsd" in groups[0]).toBe(false);
  });

  it("4. 按 tokenUsage 降序、同值 key 升序；Top5 只隐藏不丢行（纯层返回全部）", () => {
    const rows = [
      costRow("k1", { tokenUsage: 100 }),
      costRow("k2", { tokenUsage: 300 }),
      costRow("k3", { tokenUsage: 200 }),
      costRow("k4", { tokenUsage: 200 }),
      costRow("k5", { tokenUsage: 50 }),
      costRow("k6", { tokenUsage: 25 }),
      costRow("k7", { tokenUsage: 10 }),
    ];
    const flat = organizeCosts(rows, "flat");
    expect(flat[0].rows.map((r) => r.key)).toEqual(["k2", "k3", "k4", "k1", "k5", "k6", "k7"]);
    expect(flat[0].rows).toHaveLength(7); // 纯层不截断
  });

  it("5. 全未估价仍按 Token 降序", () => {
    const rows = [
      costRow("u-small", { status: "unpriced", estimatedUsd: null, tokenUsage: 10 }),
      costRow("u-large", { status: "unpriced", estimatedUsd: null, tokenUsage: 900 }),
      costRow("u-mid", { status: "unpriced", estimatedUsd: null, tokenUsage: 100 }),
    ];
    const flat = organizeCosts(rows, "flat");
    expect(flat[0].rows.map((r) => r.tokenUsage)).toEqual([900, 100, 10]);
  });

  it("6. 两种布局 row.key 集合一致（只是组织方式不同）", () => {
    const rows = [
      costRow("a", { profileId: "p1", tokenUsage: 300 }),
      costRow("b", { profileId: "p2", tokenUsage: 200 }),
      costRow("c", { profileId: null, sources: ["claude"], kind: "unknown", tokenUsage: 100 }),
    ];
    const keys = (layout: "channel" | "flat") =>
      layout === "channel"
        ? organizeCosts(rows, layout)
            .flatMap((g) => g.rows.map((r) => r.key))
            .sort()
        : organizeCosts(rows, layout)[0]
            .rows.map((r) => r.key)
            .sort();
    expect(keys("channel")).toEqual(keys("flat"));
    expect(keys("channel")).toEqual(["a", "b", "c"]);
  });

  it("6b. 同显示渠道跨工具合并；不同显示渠道即使模型相同也分行", () => {
    const rows = [
      costRow("acme-codex", {
        profileId: null,
        kind: "observed",
        sources: ["codex"],
        tokenUsage: 300,
        channelKey: "provider:Acme",
        channelKind: "alias",
        displayProvider: "Acme",
        modelId: "gpt-5",
      }),
      costRow("acme-claude", {
        profileId: null,
        kind: "observed",
        sources: ["claude"],
        tokenUsage: 200,
        channelKey: "provider:Acme",
        channelKind: "alias",
        displayProvider: "Acme",
        modelId: "gpt-5",
      }),
      costRow("other", {
        profileId: null,
        kind: "observed",
        sources: ["codex"],
        tokenUsage: 100,
        channelKey: "provider:Other",
        channelKind: "provider",
        displayProvider: "Other",
        modelId: "gpt-5",
      }),
    ];
    const channel = organizeCosts(rows, "channel");
    expect(channel.map((g) => g.key)).toEqual(["provider:Acme", "provider:Other"]);
    expect(channel[0].rows).toHaveLength(2);
    // 平铺：行渠道名 = costChannelLabel（同名渠道多行；不同渠道即使模型相同也分行）
    const flat = organizeCosts(rows, "flat");
    expect(flat[0].rows.map((r) => costChannelLabel(r))).toEqual(["Acme", "Acme", "Other"]);
  });
});

describe("costRows.costGroupsView（Task 5 四维分组费用）", () => {
  it("6c. 组按窗口 Token 降序、同值 key 升序；折叠取前五，展开不重排、不重算", () => {
    const groups = [
      costGroup("g5", { tokenUsage: 50 }),
      costGroup("g1", { tokenUsage: 900 }),
      costGroup("g4", { tokenUsage: 200 }),
      costGroup("g2", { tokenUsage: 200 }),
      costGroup("g7", { tokenUsage: 10 }),
      costGroup("g6", { tokenUsage: 100 }),
      costGroup("g3", { tokenUsage: 300 }),
    ];
    const collapsed = costGroupsView(groups, false);
    expect(collapsed.groups.map((g) => g.key)).toEqual(["g1", "g3", "g2", "g4", "g6", "g5", "g7"]);
    expect(collapsed.visible.map((g) => g.key)).toEqual(["g1", "g3", "g2", "g4", "g6"]);
    expect(collapsed.hiddenCount).toBe(2);

    const expandedView = costGroupsView(groups, true);
    expect(expandedView.hiddenCount).toBe(0);
    expect(expandedView.visible.map((g) => g.key)).toEqual(collapsed.groups.map((g) => g.key));
    // 已展示组仍是同一引用（值/次序不重算）
    for (let i = 0; i < collapsed.visible.length; i += 1) {
      expect(expandedView.visible[i]).toBe(collapsed.visible[i]);
    }
    // 纯层不造组级金额小计
    expect("subtotal" in collapsed.groups[0]).toBe(false);
  });
});

describe("costFormat.formatUsd", () => {
  it("7. null / 0 / 小额 / 大数 / 尾零 / 非法 / 负号", () => {
    expect(formatUsd(null)).toBeNull();
    expect(formatUsd("0")).toBe("$0.00");
    expect(formatUsd("0.000529")).toBe("$0.000529");
    expect(formatUsd("0.5")).toBe("$0.50");
    expect(formatUsd("1.2300")).toBe("$1.23");
    expect(formatUsd("1234567.89")).toBe("$1,234,567.89");
    // 大数不用科学计数法
    expect(formatUsd("1000000000000000000000")).toBe("$1,000,000,000,000,000,000,000.00");
    expect(formatUsd("1000000000000000000000")).not.toMatch(/e/i);

    // 非法字符串一律 null（不静默当 0）
    for (const bad of ["", "abc", "1.", ".5", "1e3", "1,000", " 1", "1 ", "-1", "+1", "NaN"]) {
      expect(formatUsd(bad), bad).toBeNull();
    }
  });
});

const GROUPS: UsageCostGroup[] = [
  costGroup("channel:provider:OpenAI", {
    tokenUsage: 700,
    displayProvider: "OpenAI",
    channelKind: "alias",
    rows: [
      costRow("channel:provider:OpenAI|cost:codex:gpt-5:priced", {
        profileId: null,
        kind: "observed",
        tokenUsage: 700,
        estimatedUsd: "0.1",
        channelKey: "provider:OpenAI",
        channelKind: "alias",
        displayProvider: "OpenAI",
        modelId: "gpt-5",
      }),
    ],
  }),
  costGroup("channel:bp:p2", {
    tokenUsage: 600,
    label: "Profile Two",
    billingProfileId: "p2",
    attributionKind: "userAssigned",
    channelKey: "bp:p2",
    channelKind: "billingProfile",
    displayProvider: "Profile Two",
    observedProvider: null,
    observedProviders: [],
    rows: [
      costRow("channel:bp:p2|cost:claude:gpt-5:priced", {
        profileId: "p2",
        tokenUsage: 600,
        estimatedUsd: "0.2",
        modelId: "gpt-5",
      }),
    ],
  }),
  costGroup("channel:provider:OpenRouter", {
    tokenUsage: 500,
    label: "OpenRouter",
    status: "partial",
    coverageRate: 0.5,
    estimatedUsd: "0.0002",
    channelKey: "provider:OpenRouter",
    channelKind: "alias",
    displayProvider: "OpenRouter",
    modelId: "claude-sonnet-4-5",
    rows: [
      costRow("channel:provider:OpenRouter|cost:claude:claude:partial", {
        profileId: null,
        kind: "observed",
        tokenUsage: 500,
        status: "partial",
        estimatedUsd: "0.0002",
        coverageRate: 0.5,
        modelId: "claude-sonnet-4-5",
        reasons: ["unpricedComponent"],
        channelKey: "provider:OpenRouter",
        channelKind: "alias",
        displayProvider: "OpenRouter",
      }),
    ],
  }),
  costGroup("channel:unassigned", {
    tokenUsage: 400,
    label: "usage.label.unassignedChannel",
    attributionKind: "unknown",
    channelKey: "unassigned",
    channelKind: "unassigned",
    displayProvider: null,
    observedProvider: null,
    observedProviders: [],
    rows: [
      costRow("channel:unassigned|cost:claude:gpt-u:unpriced", {
        profileId: null,
        kind: "unknown",
        sources: ["claude"],
        tokenUsage: 400,
        status: "unpriced",
        estimatedUsd: null,
        coverageRate: null,
        modelId: "gpt-u",
        reasons: ["noPrice"],
        channelKey: "unassigned",
        channelKind: "unassigned",
        displayProvider: null,
      }),
    ],
  }),
  costGroup("channel:provider:Zhipu", {
    tokenUsage: 300,
    label: "Zhipu",
    channelKey: "provider:Zhipu",
    channelKind: "provider",
    displayProvider: "Zhipu",
    observedProvider: "zhipu",
    observedProviders: ["zhipu"],
    modelId: "glm-5.3",
    rows: [
      costRow("channel:provider:Zhipu|cost:zcode:glm-5.3:priced", {
        profileId: null,
        kind: "observed",
        sources: ["zcode"],
        tokenUsage: 300,
        estimatedUsd: "0",
        modelId: "glm-5.3",
        channelKey: "provider:Zhipu",
        channelKind: "provider",
        displayProvider: "Zhipu",
      }),
    ],
  }),
  costGroup("channel:provider:DeepSeek", {
    tokenUsage: 200,
    label: "DeepSeek",
    channelKey: "provider:DeepSeek",
    channelKind: "provider",
    displayProvider: "DeepSeek",
    observedProvider: "deepseek",
    observedProviders: ["deepseek"],
    modelId: "deepseek-v4.1-flash",
    rows: [
      costRow("channel:provider:DeepSeek|cost:codex:deepseek:priced", {
        profileId: null,
        kind: "observed",
        tokenUsage: 200,
        modelId: "deepseek-v4.1-flash",
        channelKey: "provider:DeepSeek",
        channelKind: "provider",
        displayProvider: "DeepSeek",
      }),
    ],
  }),
  costGroup("channel:ambiguous", {
    tokenUsage: 100,
    label: "usage.label.ambiguousChannel",
    attributionKind: "ambiguous",
    channelKey: "ambiguous",
    channelKind: "ambiguous",
    displayProvider: null,
    observedProvider: null,
    observedProviders: ["acme", "beta"],
    modelId: "mixed-model",
    rows: [
      costRow("channel:ambiguous|cost:workbuddy:mixed:priced", {
        profileId: null,
        kind: "ambiguous",
        sources: ["workbuddy"],
        tokenUsage: 100,
        modelId: "mixed-model",
        channelKey: "ambiguous",
        channelKind: "ambiguous",
        displayProvider: null,
      }),
    ],
  }),
];

function CardHarness({
  initialOpen = false,
  initialView = "billingProfile",
}: {
  initialOpen?: boolean;
  initialView?: CostTrendView;
}) {
  const [open, setOpen] = useState(initialOpen);
  const [view, setView] = useState<CostTrendView>(initialView);
  // 旧卡壳测试从「按渠道」起；视图默认全部只影响新图与三档按钮。
  return (
    <UsageCostCard
      range={RANGE}
      open={open}
      onOpenChange={setOpen}
      t={tf}
      view={view}
      onViewChange={setView}
    />
  );
}

function renderCard(
  groups: UsageCostGroup[] = GROUPS,
  pricing: PricingStatus = PRICING_FRESH,
  initialOpen = true
) {
  const restore = override({
    usage_grouped_costs: () => Promise.resolve(groupedCostsOf(groups, pricing)),
    usage_pricing_get: () => Promise.resolve(pricing),
    usage_billing_get: () => Promise.resolve(BILLING),
    usage_pricing_set_enabled: () => Promise.resolve({ ...PRICING_FRESH, enabled: true }),
  });
  render(wrap(<CardHarness initialOpen={initialOpen} />));
  return restore;
}

describe("UsageCostCard · 币种快捷切换与管理入口（2026-10-20 计划 Task 7）", () => {
  it("7a. 表头 USD/CNY 切换取后端双币原生值；换算金额带 data-converted 虚线；CNY 图例仅 CNY 显示", async () => {
    const rows = [
      costRow("cur", {
        estimatedUsd: "0.1",
        estimatedCny: "0.72",
        tokenUsage: 1500,
        coverageRate: 1,
        components: {
          input: {
            tokens: 1000,
            unitUsdPerMillion: "2",
            estimatedUsd: "0.002",
            unitCnyPerMillion: "14.4",
            estimatedCny: "0.0144",
            usdConverted: false,
            cnyConverted: true,
          },
          cacheRead: null,
          cacheWrite: null,
          output: {
            tokens: 500,
            unitUsdPerMillion: "10",
            estimatedUsd: "0.005",
            unitCnyPerMillion: "72",
            estimatedCny: "0.036",
            usdConverted: false,
            cnyConverted: true,
          },
        },
      }),
    ];
    const groups = [costGroup("channel:bp:p1", { tokenUsage: 1500, rows })];
    const restore = renderCard(groups, PRICING_FRESH, true);
    await screen.findByTestId("usage-cost-body");

    // 默认 USD：原生 USD 值、无换算标记；图例只在 CNY 出现
    expect(screen.getByTestId("usage-cost-amount-cur")).toHaveTextContent("$0.10");
    expect(
      screen.getByTestId("usage-cost-amount-cur").querySelector('[data-converted="false"]')
    ).toBeTruthy();
    expect(screen.queryByTestId("usage-cost-converted-legend")).toBeNull();
    expect(screen.getByTestId("usage-cost-table-currency-usd")).toHaveAttribute(
      "aria-pressed",
      "true"
    );
    fireEvent.click(screen.getByTestId("usage-cost-table-detail-toggle-cur"));
    expect(screen.getByTestId("usage-cost-details-cur")).toHaveTextContent("2.00 USD / 1M tokens");

    // 切 CNY：金额/分项金额/单价全部取后端原生 CNY 值；换算分量带虚线标记；图例出现
    fireEvent.click(screen.getByTestId("usage-cost-table-currency-cny"));
    await waitFor(() =>
      expect(screen.getByTestId("usage-cost-amount-cur")).toHaveTextContent("¥0.72")
    );
    expect(screen.getByTestId("usage-cost-table-currency-cny")).toHaveAttribute(
      "aria-pressed",
      "true"
    );
    const amountCell = screen.getByTestId("usage-cost-amount-cur");
    expect(amountCell.querySelector('[data-converted="true"]')).toBeTruthy();
    expect(amountCell.querySelector('[data-converted="true"]')?.className).toContain(
      "decoration-dashed"
    );
    // CNY 图例（卡头摘要处声明虚线含义）
    expect(screen.getByTestId("usage-cost-converted-legend")).toHaveTextContent(
      tf("usage.cost.convertedLegend")
    );
    const details = screen.getByTestId("usage-cost-details-cur");
    expect(details).toHaveTextContent("14.40 CNY / 1M tokens");
    expect(details).toHaveTextContent("72.00 CNY / 1M tokens");
    expect(details).not.toHaveTextContent("2.00 USD / 1M tokens");
    restore();
  });

  it("7a-2. 同步价格按钮：调用 refresh；同步中 disabled + spinner；成功出 status；失败出 alert", async () => {
    // 可控模式：deferred promise 手动放行，锁定「同步中」中间态
    let release!: (status: PricingStatus) => void;
    const restore = override({
      usage_grouped_costs: () => Promise.resolve(groupedCostsOf(GROUPS, PRICING_FRESH)),
      usage_pricing_get: () => Promise.resolve(PRICING_FRESH),
      usage_billing_get: () => Promise.resolve(BILLING),
      usage_pricing_refresh: () =>
        new Promise<PricingStatus>((resolve) => {
          release = resolve;
        }),
    });
    render(wrap(<CardHarness initialOpen />));
    await screen.findByTestId("usage-cost-body");

    const sync = screen.getByTestId("usage-cost-sync");
    expect(sync).not.toBeDisabled();
    fireEvent.click(sync);
    // 同步中：按钮 disabled，RefreshCw 进入旋转态
    await waitFor(() => expect(screen.getByTestId("usage-cost-sync")).toBeDisabled());
    expect(screen.getByTestId("usage-cost-sync").querySelector(".animate-spin")).toBeTruthy();
    expect(callsOf("usage_pricing_refresh")).toHaveLength(1);
    // 中间态无成功/失败文案
    expect(screen.queryByTestId("usage-cost-sync-status")).toBeNull();
    expect(screen.queryByTestId("usage-cost-sync-error")).toBeNull();

    // 成功：status（role=status）带快照时间
    release({ ...PRICING_FRESH, fetchedAt: 1_760_000_000_000, lastError: null });
    await waitFor(() =>
      expect(screen.getByTestId("usage-cost-sync-status")).toHaveAttribute("role", "status")
    );
    expect(screen.getByTestId("usage-cost-sync-status").textContent).toContain("价格已同步");
    expect(screen.queryByTestId("usage-cost-sync-error")).toBeNull();
    expect(screen.getByTestId("usage-cost-sync")).not.toBeDisabled();
    restore();

    // 失败（返回体带 lastError）：role=alert，成功文案不出现
    let reject!: (e: unknown) => void;
    const restore2 = override({
      usage_grouped_costs: () => Promise.resolve(groupedCostsOf(GROUPS, PRICING_FRESH)),
      usage_pricing_get: () => Promise.resolve(PRICING_FRESH),
      usage_billing_get: () => Promise.resolve(BILLING),
      usage_pricing_refresh: () =>
        new Promise<PricingStatus>((_resolve, rej) => {
          reject = rej;
        }),
    });
    fireEvent.click(screen.getByTestId("usage-cost-sync"));
    await waitFor(() => expect(screen.getByTestId("usage-cost-sync")).toBeDisabled());
    reject({ code: "usage-internal", detail: "network down" });
    const alert = await screen.findByTestId("usage-cost-sync-error");
    expect(alert).toHaveAttribute("role", "alert");
    expect(alert.textContent).toContain("network down");
    expect(screen.queryByTestId("usage-cost-sync-status")).toBeNull();
    expect(screen.getByTestId("usage-cost-sync")).not.toBeDisabled();
    restore2();
  });

  it("7a-3. refresh resolve 但 lastError 非空：走失败态（role=alert + 错误文案），按钮恢复可用", async () => {
    // 与 reject 同一条失败分支：后端把网络失败折叠进返回体的 lastError（P2 复审补例）
    const restore = override({
      usage_grouped_costs: () => Promise.resolve(groupedCostsOf(GROUPS, PRICING_FRESH)),
      usage_pricing_get: () => Promise.resolve(PRICING_FRESH),
      usage_billing_get: () => Promise.resolve(BILLING),
      usage_pricing_refresh: () => Promise.resolve({ ...mockPricingStatus(), lastError: "boom" }),
    });
    render(wrap(<CardHarness initialOpen />));
    await screen.findByTestId("usage-cost-body");

    fireEvent.click(screen.getByTestId("usage-cost-sync"));
    const alert = await screen.findByTestId("usage-cost-sync-error");
    expect(alert).toHaveAttribute("role", "alert");
    expect(alert.textContent).toContain("boom");
    // 成功文案不出现；按钮回到可用
    expect(screen.queryByTestId("usage-cost-sync-status")).toBeNull();
    expect(screen.getByTestId("usage-cost-sync")).not.toBeDisabled();
    restore();
  });

  it("7a-4. 定价未启用（enabled=false）：不渲染同步价格按钮（管理入口保留）", async () => {
    const disabled: PricingStatus = { ...PRICING_FRESH, enabled: false };
    const restore = renderCard(GROUPS, disabled, true);
    await screen.findByTestId("usage-cost-body");

    expect(screen.queryByTestId("usage-cost-sync")).toBeNull();
    // 卡头其余操作不受影响
    expect(screen.getByTestId("usage-cost-manage")).toBeTruthy();
    restore();
  });

  it("7b. 「管理配置」打开与设置页共用的配置弹窗；打开才拉观察条目，关闭卸载", async () => {
    const restore = renderCard(GROUPS, PRICING_FRESH, true);
    await screen.findByTestId("usage-cost-body");

    // 关闭态：D 卡下方不常驻配置卡，也没有弹窗壳 / 配置面板
    expect(screen.queryByTestId("usage-config-dialog-cost")).toBeNull();
    expect(screen.queryByTestId("usage-config-panel-cost")).toBeNull();
    expect(screen.queryByRole("dialog")).toBeNull();
    const entriesCallsBefore = callsOf("usage_observed_entries_get").length;

    // manage = aria-haspopup=dialog 的触发按钮（不再是内嵌折叠卡的 aria-expanded 开关）
    const manage = screen.getByTestId("usage-cost-manage");
    expect(manage).toHaveTextContent(i18n.t("usage.cost.manage"));
    expect(manage).toHaveAttribute("aria-haspopup", "dialog");
    expect(manage).not.toHaveAttribute("aria-expanded");

    // 点开：role=dialog 的弹窗挂载（与设置页同一壳，testid 带实例前缀）
    fireEvent.click(manage);
    const dialog = await screen.findByRole("dialog");
    expect(dialog).toHaveAttribute("data-testid", "usage-config-dialog-cost");
    expect(within(dialog).getByTestId("usage-config-panel-cost")).toBeTruthy();
    // 观察条目查询由弹窗打开触发（面板只在打开态挂载）
    await waitFor(() =>
      expect(callsOf("usage_observed_entries_get").length).toBeGreaterThan(entriesCallsBefore)
    );
    // 高级覆盖默认收起：Manager 仍未挂载
    expect(screen.queryByTestId("price-override-manager")).toBeNull();

    // Esc 关闭：弹窗连同面板一起卸载。不预先 blur/移动焦点——生产侧 onOpenAutoFocus
    // 已把初始焦点放到弹窗标题，这里直接 Esc 必须一次生效（回归修复本身）。
    fireEvent.keyDown(dialog, { key: "Escape" });
    await waitFor(() => expect(screen.queryByTestId("usage-config-dialog-cost")).toBeNull());
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(screen.queryByTestId("usage-config-panel-cost")).toBeNull();

    // 重开再从关闭按钮（X）关闭：同样卸载
    fireEvent.click(manage);
    const reopened = await screen.findByRole("dialog");
    fireEvent.click(within(reopened).getByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByTestId("usage-config-dialog-cost")).toBeNull());
    restore();
  });
});

describe("UsageCostCard · 四维分组与 Top5（2026-12-09 Task 5）", () => {
  it("10. 默认折叠不挂载正文；展开后默认按渠道、前五组 + 显示更多、组内原明细；切维度独立重查", async () => {
    const restore = renderCard(GROUPS, PRICING_FRESH, false);

    // 默认折叠：卡头常在，正文不挂载
    expect(screen.getByTestId("usage-fold-toggle-cost")).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByTestId("usage-cost-body")).toBeNull();
    expect(screen.queryAllByTestId(/^usage-cost-row-/)).toHaveLength(0);
    expect(screen.getByText("按模型参考 API 价估算，非实际支出")).toBeTruthy();

    // 键盘展开（Enter / Space 均可操作原生按钮）
    const user = userEvent.setup();
    const toggle = screen.getByTestId("usage-fold-toggle-cost");
    toggle.focus();
    await user.keyboard("{Enter}");
    await waitFor(() => expect(screen.getByTestId("usage-cost-body")).toBeTruthy());
    expect(toggle).toHaveAttribute("aria-expanded", "true");

    // 增量 Task 5 四档按钮固定顺序：渠道 → 模型 → 工具 → 全部（本 Harness 受控为渠道）
    const dims = ["billingProfile", "model", "tool", "total"] as const;
    const buttons = dims.map((dim) => screen.getByTestId(`usage-cost-group-${dim}`));
    for (let i = 1; i < buttons.length; i += 1) {
      expect(buttons[i - 1].compareDocumentPosition(buttons[i])).toBe(
        Node.DOCUMENT_POSITION_FOLLOWING
      );
    }
    for (const dim of dims) {
      expect(screen.getByTestId(`usage-cost-group-${dim}`)).toHaveAttribute(
        "aria-pressed",
        String(dim === "billingProfile")
      );
    }
    expect(screen.getByTestId("usage-cost-group-model")).toHaveTextContent("按模型");

    // 前五组（Token 降序）：OpenAI/Profile Two/OpenRouter/未指定渠道/Zhipu；DeepSeek 与
    // 可能混合被折叠（组数 7 > 5）。
    expect(screen.getAllByTestId(/^usage-cost-group-/).length).toBeGreaterThanOrEqual(5);
    const visibleLabels = screen
      .getAllByTestId(/^usage-cost-group-label-/)
      .map((el) => el.textContent);
    expect(visibleLabels).toEqual(["OpenAI", "Profile Two", "OpenRouter", "未指定渠道", "Zhipu"]);
    // 「显示更多（2）」；无全卡总额/小计
    const more = screen.getByTestId("usage-cost-more");
    expect(more).toHaveTextContent("2");
    expect(screen.queryByTestId(/usage-cost-(total|subtotal)/)).toBeNull();
    expect(document.body.textContent).not.toContain("$总计");

    // 展开：7 组全部出现，前五组标签与次序不变
    const beforeExpand = screen
      .getAllByTestId(/^usage-cost-group-label-/)
      .map((el) => el.textContent);
    fireEvent.click(more);
    expect(more).toHaveAttribute("aria-expanded", "true");
    const afterExpand = screen
      .getAllByTestId(/^usage-cost-group-label-/)
      .map((el) => el.textContent);
    expect(afterExpand.slice(0, 5)).toEqual(beforeExpand);
    expect(afterExpand).toEqual([
      "OpenAI",
      "Profile Two",
      "OpenRouter",
      "未指定渠道",
      "Zhipu",
      "DeepSeek",
      "渠道可能混合",
    ]);

    // 渠道视图行名：组头给渠道，已知行只留模型（title 完整证据）；未指定行保留工具上下文
    expect(
      screen.getByTestId("usage-cost-name-channel:provider:OpenAI|cost:codex:gpt-5:priced")
    ).toHaveTextContent(/^gpt-5$/);
    expect(
      screen.getByTestId("usage-cost-name-channel:unassigned|cost:claude:gpt-u:unpriced")
    ).toHaveTextContent("Claude / gpt-u");

    // 切模型：独立重查（只换本卡键）、旧维度组不再冒充；切维度同时收起 Top5
    const costCallsBefore = callsOf("usage_grouped_costs").length;
    fireEvent.click(screen.getByTestId("usage-cost-group-model"));
    await waitFor(() =>
      expect(
        callsOf("usage_grouped_costs").some(
          (c) =>
            JSON.stringify(c[1]) ===
            JSON.stringify({ range: RANGE, groupBy: "model", fallbackRate: "7.2" })
        )
      ).toBe(true)
    );
    expect(callsOf("usage_grouped_costs").length).toBeGreaterThan(costCallsBefore);
    // 切维度期间卡体回到加载态；新键数据到达后按钮与选中态恢复（旧维度数据不冒充）
    await waitFor(() =>
      expect(screen.getByTestId("usage-cost-group-model")).toHaveAttribute("aria-pressed", "true")
    );
    expect(screen.getByTestId("usage-cost-group-billingProfile")).toHaveAttribute(
      "aria-pressed",
      "false"
    );
    expect(screen.getByTestId("usage-cost-more")).toHaveAttribute("aria-expanded", "false");

    restore();
  });

  it("10b. 工具/项目维度组头正确区分；未知项目走「未知项目」且不误标渠道", async () => {
    const projects: UsageCostGroup[] = [
      costGroup("project:proj-a", {
        tokenUsage: 600,
        label: "proj-a",
        attributionKind: "unknown",
        channelKey: null,
        channelKind: null,
        displayProvider: null,
        observedProvider: null,
        observedProviders: [],
        modelId: null,
        rows: [
          costRow("project:proj-a|cost:codex:gpt-5:priced", {
            profileId: null,
            kind: "unknown",
            tokenUsage: 600,
            modelId: "gpt-5",
            channelKey: "unassigned",
            channelKind: "unassigned",
            displayProvider: null,
          }),
        ],
      }),
      costGroup("project:", {
        tokenUsage: 400,
        label: "",
        attributionKind: "unknown",
        channelKey: null,
        channelKind: null,
        displayProvider: null,
        observedProvider: null,
        observedProviders: [],
        modelId: null,
        rows: [
          costRow("project:|cost:claude:gpt-5:unpriced", {
            profileId: null,
            kind: "unknown",
            sources: ["claude"],
            tokenUsage: 400,
            status: "unpriced",
            estimatedUsd: null,
            coverageRate: null,
            modelId: "gpt-5",
            channelKey: "unassigned",
            channelKind: "unassigned",
            displayProvider: null,
          }),
        ],
      }),
      costGroup("project:proj-b", {
        tokenUsage: 300,
        label: "proj-b",
        attributionKind: "ambiguous",
        channelKey: null,
        channelKind: null,
        displayProvider: null,
        observedProvider: null,
        observedProviders: [],
        modelId: null,
        rows: [
          costRow("project:proj-b|cost:zcode:mixed:priced", {
            profileId: null,
            kind: "ambiguous",
            sources: ["zcode"],
            tokenUsage: 300,
          }),
        ],
      }),
    ];

    function ProjectHarness() {
      const [group, setGroup] = useState<DistributionGroup>("project");
      return (
        <UsageCostCard
          range={RANGE}
          open
          onOpenChange={() => {}}
          t={tf}
          groupBy={group}
          onGroupByChange={setGroup}
        />
      );
    }

    const restore = override({
      usage_grouped_costs: () => Promise.resolve(groupedCostsOf(projects, PRICING_FRESH)),
      usage_pricing_get: () => Promise.resolve(PRICING_FRESH),
      usage_billing_get: () => Promise.resolve(BILLING),
    });
    render(wrap(<ProjectHarness />));
    await screen.findByTestId("usage-cost-body");

    const labels = await waitFor(() =>
      screen.getAllByTestId(/^usage-cost-group-label-/).map((el) => el.textContent)
    );
    expect(labels).toEqual(["proj-a", "未知项目", "proj-b"]);
    // 未知项目组头不误标渠道（无「未指定渠道」前缀/组名）
    expect(screen.getByTestId("usage-cost-group-label-project:")).toHaveTextContent(/^未知项目$/);
    // 组内行仍保留原模型与渠道上下文（项目组头之外）
    expect(
      screen.getByTestId("usage-cost-name-project:|cost:claude:gpt-5:unpriced")
    ).toHaveTextContent("未指定渠道 · Claude / gpt-5");

    // 增量 Task 5 起费用卡只保留渠道 / 模型 / 全部三档；工具/项目仅保留旧受控入口的组头证据。
    restore();
  });

  it("10c. 三档下模型视图组头保留原模型身份与渠道证据", async () => {
    const modelGroups: UsageCostGroup[] = [
      costGroup("model:provider:Acme:gpt-5", {
        tokenUsage: 500,
        label: "Acme / gpt-5",
        channelKey: "provider:Acme",
        channelKind: "alias",
        displayProvider: "Acme",
      }),
    ];
    const restore = override({
      usage_grouped_costs: () => Promise.resolve(groupedCostsOf(modelGroups, PRICING_FRESH)),
      usage_pricing_get: () => Promise.resolve(PRICING_FRESH),
      usage_billing_get: () => Promise.resolve(BILLING),
    });
    function ModelHarness() {
      const [view, setView] = useState<CostTrendView>("model");
      return (
        <UsageCostCard
          range={RANGE}
          open
          onOpenChange={() => {}}
          t={tf}
          view={view}
          onViewChange={setView}
        />
      );
    }
    render(wrap(<ModelHarness />));
    await waitFor(() =>
      expect(
        screen.getByTestId("usage-cost-group-label-model:provider:Acme:gpt-5").textContent
      ).toBe("Acme / gpt-5")
    );
    expect(screen.getByTestId("usage-cost-group-model")).toHaveAttribute("aria-pressed", "true");
    restore();
  });

  it("11. stale 快照显示日期与降级标记；无快照不自动开启，点击后才 setEnabled", async () => {
    let restore = renderCard(GROUPS, PRICING_STALE, true);
    expect(await screen.findByTestId("usage-cost-stale")).toHaveTextContent("已过期");
    expect(screen.getByTestId("usage-cost-stale")).toHaveTextContent(/\d{4}/);
    restore();

    // 无快照：只显示入口，点击前绝不调用 setEnabled
    restore = renderCard([], PRICING_EMPTY, true);
    const enable = await screen.findByTestId("usage-cost-enable-pricing");
    expect(callsOf("usage_pricing_set_enabled")).toHaveLength(0);
    fireEvent.click(enable);
    await waitFor(() =>
      expect(callsOf("usage_pricing_set_enabled")[0]?.[1]).toEqual({ enabled: true })
    );
    restore();
  });

  it("12. D 查询错误只替换卡体并可重试；不出现费用行", async () => {
    const restore = override({
      usage_grouped_costs: () => Promise.reject({ code: "usage-db-failed", detail: "cost boom" }),
      usage_pricing_get: () => Promise.resolve(PRICING_FRESH),
      usage_billing_get: () => Promise.resolve(BILLING),
    });
    render(wrap(<CardHarness initialOpen />));

    const error = await screen.findByTestId("usage-cost-error");
    expect(error).toHaveTextContent("cost boom");
    expect(screen.queryAllByTestId(/^usage-cost-row-/)).toHaveLength(0);
    const before = callsOf("usage_grouped_costs").length;
    fireEvent.click(within(error).getByRole("button", { name: "重试" }));
    await waitFor(() => expect(callsOf("usage_grouped_costs").length).toBeGreaterThan(before));

    restore();
  });

  it("13. 缺价组不是零：金额列「未估价」，且无全卡总额；币种切换不重查", async () => {
    const restore = renderCard(GROUPS, PRICING_FRESH, true);
    await screen.findByTestId("usage-cost-body");

    // 未指定渠道组内唯一行 = 缺价（unpriced/null）
    const amount = screen.getByTestId(
      "usage-cost-amount-channel:unassigned|cost:claude:gpt-u:unpriced"
    );
    expect(amount).toHaveTextContent("未估价");
    expect(amount.textContent).not.toContain("$0.00");
    expect(screen.queryByTestId(/usage-cost-(total|subtotal)/)).toBeNull();

    // 币种切换只换显示层：不新增 usage_grouped_costs 查询
    const callsBefore = callsOf("usage_grouped_costs").length;
    fireEvent.click(screen.getByTestId("usage-cost-table-currency-cny"));
    await waitFor(() =>
      expect(screen.getByTestId("usage-cost-table-currency-cny")).toHaveAttribute(
        "aria-pressed",
        "true"
      )
    );
    expect(callsOf("usage_grouped_costs").length).toBe(callsBefore);
    restore();
  });

  it("14. 定价事件失效 pricing/costs：无快照 → 有快照并出现数据；refreshing 文案可见", async () => {
    let pricingState = PRICING_EMPTY;
    let groups: UsageCostGroup[] = [];
    const restore = override({
      usage_grouped_costs: () => Promise.resolve(groupedCostsOf(groups, pricingState)),
      usage_pricing_get: () => Promise.resolve(pricingState),
      usage_billing_get: () => Promise.resolve(BILLING),
    });

    const mockedListen = vi.mocked(listen);
    const original = mockedListen.getMockImplementation();
    let fire: (() => void) | null = null;
    mockedListen.mockImplementation(async (_event, handler) => {
      fire = () => (handler as () => void)();
      return () => {};
    });

    render(wrap(<CardHarness initialOpen />));
    expect(await screen.findByTestId("usage-cost-enable-pricing")).toBeTruthy();
    await waitFor(() => expect(fire).not.toBeNull());

    // 事件后：pricing 与 costs 同时失效重取，无快照 → 有数据
    pricingState = { ...PRICING_FRESH, refreshing: true };
    groups = GROUPS;
    fire!();
    await waitFor(() => expect(screen.queryByTestId("usage-cost-enable-pricing")).toBeNull());
    await waitFor(() =>
      expect(screen.getAllByTestId(/^usage-cost-row-/).length).toBeGreaterThan(0)
    );
    expect(screen.getByTestId("usage-cost-refreshing")).toHaveTextContent("正在刷新");

    if (original) mockedListen.mockImplementation(original);
    restore();
  });
});

// ── 增量 Task 5：费用上图下表接线（共用维度按钮 + 单蓝柱/分组柱 + 表保护）────────
import { mockUsageCostTrend } from "@/lib/usage/mockFixtures";
import type { CostTrendView, UsageCostTrend } from "@/types/usageV2";

function trendFor(view: CostTrendView): UsageCostTrend {
  return mockUsageCostTrend(RANGE, view);
}

function renderCardWithTrend(view: CostTrendView = "billingProfile") {
  const restore = override({
    usage_grouped_costs: () => Promise.resolve(groupedCostsOf(GROUPS, PRICING_FRESH)),
    // 按 IPC 实际 view 参数返回对应夹具，切维度能拿到新视图数据
    usage_cost_trend: (_cmd, args) =>
      Promise.resolve(
        trendFor(((args as { view?: CostTrendView })?.view ?? view) as CostTrendView)
      ),
    usage_pricing_get: () => Promise.resolve(PRICING_FRESH),
    usage_billing_get: () => Promise.resolve(BILLING),
    usage_pricing_set_enabled: () => Promise.resolve({ ...PRICING_FRESH, enabled: true }),
  });
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  function Harness() {
    const [current, setCurrent] = useState<CostTrendView>(view);
    return (
      <UsageCostCard
        range={RANGE}
        open
        onOpenChange={() => {}}
        t={tf}
        view={current}
        onViewChange={setCurrent}
      />
    );
  }
  render(wrap(<Harness />, client));
  return { restore, client };
}

describe("UsageCostCard · 费用趋势图接线（增量 Task 5）", () => {
  it("20. 默认全部：最右「全部」选中，图上单蓝柱无图例/展开，下表仍复用原模型分组逐价行", async () => {
    const { restore } = renderCardWithTrend("total");
    await screen.findByTestId("usage-cost-body");
    await screen.findByTestId("usage-cost-trend-svg");

    // 共用维度按钮四档，全部最右默认
    const ids = screen.getAllByTestId(/^usage-cost-group-(billingProfile|model|tool|total)$/);
    expect(ids).toHaveLength(4);
    expect(screen.getByTestId("usage-cost-group-total")).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByTestId("usage-cost-group-tool")).toHaveTextContent("按工具");

    // 全部图：单蓝柱，无分组图例/展开按钮
    expect(screen.getAllByTestId("usage-cost-trend-bar").length).toBeGreaterThan(0);
    expect(screen.queryByTestId("usage-cost-trend-legend")).toBeNull();
    expect(screen.queryByTestId("usage-cost-trend-expand")).toBeNull();

    // 下表不变成一行总计，仍是原模型组（默认全部 → 下表 model 维度原分组）
    expect(screen.getAllByTestId(/^usage-cost-row-/).length).toBeGreaterThan(0);
    expect(screen.queryByTestId(/usage-cost-(total|subtotal)/)).toBeNull();
    const trendCalls = callsOf("usage_cost_trend");
    expect(trendCalls).toHaveLength(1);
    expect(trendCalls[0][1]).toEqual({
      range: RANGE,
      view: "total",
      fallbackRate: "7.2",
    });
    restore();
  });

  it("按工具同时切换费用图和明细的查询维度", async () => {
    const { restore } = renderCardWithTrend("total");
    await screen.findByTestId("usage-cost-trend-svg");
    fireEvent.click(screen.getByTestId("usage-cost-group-tool"));
    await screen.findByTestId("usage-cost-trend-legend");
    expect(callsOf("usage_cost_trend").at(-1)?.[1]).toMatchObject({ view: "tool" });
    expect(callsOf("usage_grouped_costs").at(-1)?.[1]).toMatchObject({ groupBy: "tool" });
    restore();
  });

  it("21. 切渠道/模型：图按费额榜、表按 Token 榜，二者互不联动；切维度只换图查询", async () => {
    const { restore } = renderCardWithTrend("billingProfile");
    await screen.findByTestId("usage-cost-trend-svg");

    // 渠道图有图例（前五 + 其他，若组数 > 5）
    expect(screen.getByTestId("usage-cost-trend-legend")).toBeTruthy();
    const before = callsOf("usage_cost_trend").length;
    fireEvent.click(screen.getByTestId("usage-cost-group-model"));
    await waitFor(() =>
      expect(
        callsOf("usage_cost_trend").some(
          (c) => (c[1] as { view?: string } | undefined)?.view === "model"
        )
      ).toBe(true)
    );
    expect(callsOf("usage_cost_trend").length).toBeGreaterThan(before);
    // 图展开不影响下表 Top5（切维度各自收起）
    await waitFor(() => expect(screen.getByTestId("usage-cost-more")).toBeTruthy());
    expect(screen.getByTestId("usage-cost-more")).toHaveAttribute("aria-expanded", "false");
    restore();
  });

  it("22. 图失败不抹掉有效下表；图仍可单独重试", async () => {
    const restore = override({
      usage_grouped_costs: () => Promise.resolve(groupedCostsOf(GROUPS, PRICING_FRESH)),
      usage_cost_trend: () => Promise.reject({ code: "usage-db-failed", detail: "trend boom" }),
      usage_pricing_get: () => Promise.resolve(PRICING_FRESH),
      usage_billing_get: () => Promise.resolve(BILLING),
    });
    render(wrap(<CardHarness initialOpen />));
    await screen.findByTestId("usage-cost-body");
    expect(await screen.findByTestId("usage-cost-trend-error")).toHaveTextContent("trend boom");
    // 下表仍渲染
    expect(screen.getAllByTestId(/^usage-cost-row-/).length).toBeGreaterThan(0);
    const before = callsOf("usage_cost_trend").length;
    fireEvent.click(
      within(screen.getByTestId("usage-cost-trend-error")).getByRole("button", { name: "重试" })
    );
    await waitFor(() => expect(callsOf("usage_cost_trend").length).toBeGreaterThan(before));
    restore();
  });

  it("23. 币种切换只用后端原生双币值、不触发新查询；提示随币种", async () => {
    const { restore } = renderCardWithTrend("model");
    await screen.findByTestId("usage-cost-trend-svg");
    const before = callsOf("usage_cost_trend").length;
    fireEvent.click(screen.getByTestId("usage-cost-table-currency-cny"));
    await waitFor(() =>
      expect(screen.getByTestId("usage-cost-table-currency-cny")).toHaveAttribute(
        "aria-pressed",
        "true"
      )
    );
    expect(callsOf("usage_cost_trend").length).toBe(before);
    // 提示补 CNY 符号（用 fixture 的 CNY 金额）
    fireEvent.pointerEnter(screen.getAllByTestId("usage-cost-trend-hit")[0]);
    expect(screen.getByTestId("usage-cost-trend-tooltip").textContent).toContain("¥");
    restore();
  });
});

function valUsd(
  amount: string | null,
  tokenUsage: number,
  hasSamples = true
): import("@/types/usageV2").CostTrendValue {
  const c = {
    amount,
    pricedTokens: amount === null ? 0 : tokenUsage,
    unpricedTokens: amount === null ? tokenUsage : 0,
    coverageRate: amount === null ? null : 1,
    status: (amount === null ? "unpriced" : "priced") as import("@/types/usageV2").CostStatus,
    converted: false,
  };
  return { hasSamples, tokenUsage, usd: c, cny: { ...c } };
}

describe("UsageCostCard · Task6 图/表独立与空态区分", () => {
  it("30. 表 pending/error 不抹掉已成功的图；图 pending/error 不抹掉有效下表", async () => {
    let releaseCosts!: (v: UsageGroupedCosts) => void;
    const restore = override({
      usage_cost_trend: () => Promise.resolve(trendFor("total")),
      usage_grouped_costs: () =>
        new Promise<UsageGroupedCosts>((resolve) => {
          releaseCosts = resolve;
        }),
      usage_pricing_get: () => Promise.resolve(PRICING_FRESH),
      usage_billing_get: () => Promise.resolve(BILLING),
    });
    render(wrap(<CardHarness initialOpen />));
    await screen.findByTestId("usage-cost-trend-svg");
    expect(screen.queryByTestId("usage-cost-body")).toBeNull();
    releaseCosts(groupedCostsOf(GROUPS, PRICING_FRESH));
    await waitFor(() => expect(screen.getByTestId("usage-cost-body")).toBeTruthy());
    restore();

    // 反向：图失败、表成功，图表区错误但表保留
    let rejectTrend!: (e: unknown) => void;
    const restore2 = override({
      usage_cost_trend: () =>
        new Promise((_resolve, rej) => {
          rejectTrend = rej;
        }),
      usage_grouped_costs: () => Promise.resolve(groupedCostsOf(GROUPS, PRICING_FRESH)),
      usage_pricing_get: () => Promise.resolve(PRICING_FRESH),
      usage_billing_get: () => Promise.resolve(BILLING),
    });
    render(wrap(<CardHarness initialOpen />));
    await screen.findByTestId("usage-cost-body");
    rejectTrend({ code: "usage-db-failed", detail: "boom" });
    expect(await screen.findByTestId("usage-cost-trend-error")).toHaveTextContent("boom");
    expect(screen.getAllByTestId(/^usage-cost-row-/).length).toBeGreaterThan(0);
    restore2();
  });

  it("31. 空态区分：无记录 vs 全缺价 vs 无可用小时，真实免费 0 有零桶可 hover", async () => {
    const base = trendFor("total");
    const noRecords: UsageCostTrend = {
      ...base,
      buckets: [{ key: "2026-12-09T10", label: "10:00", total: valUsd(null, 0, false) }],
      total: valUsd(null, 0, false),
      state: "empty",
    };
    const restore = override({
      usage_grouped_costs: () => Promise.resolve(groupedCostsOf(GROUPS, PRICING_FRESH)),
      usage_cost_trend: () => Promise.resolve(noRecords),
      usage_pricing_get: () => Promise.resolve(PRICING_FRESH),
      usage_billing_get: () => Promise.resolve(BILLING),
    });
    render(wrap(<CardHarness initialOpen />));
    expect(await screen.findByTestId("usage-cost-trend-empty")).toHaveTextContent(
      tf("usage.cost.trend.noRecords")
    );
    restore();
    cleanup();

    // 全缺价：有样本但 amount=null，文案明确「缺价不等于零费用」
    const allUnpriced: UsageCostTrend = {
      ...base,
      buckets: [{ key: "2026-12-09T10", label: "10:00", total: valUsd(null, 100, true) }],
      total: valUsd(null, 100, true),
      state: "hasSamples",
    };
    const restore2 = override({
      usage_grouped_costs: () => Promise.resolve(groupedCostsOf(GROUPS, PRICING_FRESH)),
      usage_cost_trend: () => Promise.resolve(allUnpriced),
      usage_pricing_get: () => Promise.resolve(PRICING_FRESH),
      usage_billing_get: () => Promise.resolve(BILLING),
    });
    render(wrap(<CardHarness initialOpen />));
    expect(await screen.findByTestId("usage-cost-trend-empty")).toHaveTextContent(
      tf("usage.cost.trend.allUnpriced")
    );
    restore2();
  });

  it("32. 真实免费 0 窗口（amount='0'、有样本）保留零桶与交互，不进全缺价空态", async () => {
    const base = trendFor("total");
    const zero: UsageCostTrend = {
      ...base,
      buckets: [{ key: "2026-12-09T10", label: "10:00", total: valUsd("0", 100, true) }],
      total: valUsd("0", 100, true),
      state: "hasSamples",
    };
    const restore = override({
      usage_grouped_costs: () => Promise.resolve(groupedCostsOf(GROUPS, PRICING_FRESH)),
      usage_cost_trend: () => Promise.resolve(zero),
      usage_pricing_get: () => Promise.resolve(PRICING_FRESH),
      usage_billing_get: () => Promise.resolve(BILLING),
    });
    render(wrap(<CardHarness initialOpen />));
    expect(await screen.findByTestId("usage-cost-trend-svg")).toBeTruthy();
    expect(screen.queryByTestId("usage-cost-trend-empty")).toBeNull();
    fireEvent.pointerEnter(screen.getAllByTestId("usage-cost-trend-hit")[0]);
    const tip = screen.getByTestId("usage-cost-trend-tooltip");
    // 显示币种随测试顺序可能落 USD/CNY，只断言「零金额且非未估价」
    expect(tip.textContent).toMatch(/[¥$]0(?:\.00)?/);
    expect(tip).not.toHaveTextContent(tf("usage.cost.unpriced"));
    restore();
  });

  it("33. 无图空态（noUsableHours + dailyFallback + unplaceable）仍显示区间级说明", async () => {
    const base = trendFor("total");
    const degraded: UsageCostTrend = {
      ...base,
      buckets: [{ key: "2026-12-09T10", label: "10:00", total: valUsd(null, 0, false) }],
      total: valUsd(null, 0, false),
      state: "empty",
      noUsableHours: true,
      dailyFallback: true,
      unplaceableTokens: 42,
    };
    const restore = override({
      usage_grouped_costs: () => Promise.resolve(groupedCostsOf(GROUPS, PRICING_FRESH)),
      usage_cost_trend: () => Promise.resolve(degraded),
      usage_pricing_get: () => Promise.resolve(PRICING_FRESH),
      usage_billing_get: () => Promise.resolve(BILLING),
    });
    render(wrap(<CardHarness initialOpen />));
    const empty = await screen.findByTestId("usage-cost-trend-empty");
    expect(empty).toHaveTextContent(tf("usage.cost.trend.noUsableHours"));
    expect(empty).toHaveTextContent(tf("usage.cost.reason.timePriceDailyFallback"));
    expect(empty).toHaveTextContent(tf("usage.cost.trend.unplaceableShort", { n: "42" }));
    restore();
  });

  it("34. closed 是用量统计关闭而不是定价关闭，文案与账本无关", async () => {
    const base = trendFor("total");
    const closed: UsageCostTrend = {
      ...base,
      state: "closed",
      buckets: [],
      total: valUsd(null, 0, false),
    };
    const restore = override({
      usage_grouped_costs: () => Promise.resolve(groupedCostsOf(GROUPS, PRICING_FRESH)),
      usage_cost_trend: () => Promise.resolve(closed),
      // 定价目录本身是启用的；closed 只因用量统计主开关关闭
      usage_pricing_get: () => Promise.resolve({ ...PRICING_FRESH, enabled: true }),
      usage_billing_get: () => Promise.resolve(BILLING),
    });
    render(wrap(<CardHarness initialOpen />));
    const empty = await screen.findByTestId("usage-cost-trend-empty");
    expect(empty).toHaveTextContent(tf("usage.cost.trend.closed"));
    expect(empty.textContent).not.toContain("定价未启用");
    restore();
  });

  it("35. 跨币种空态只用当前币种判定：USD 有价/CNY 全 null 切 CNY 必须进全缺价，反向亦然；零价仍有效", async () => {
    const base = trendFor("total");
    // USD 已估、CNY 全缺价
    const usdOnly: UsageCostTrend = {
      ...base,
      buckets: [
        {
          key: "2026-12-09T10",
          label: "10:00",
          total: {
            hasSamples: true,
            tokenUsage: 100,
            usd: {
              amount: "1",
              pricedTokens: 100,
              unpricedTokens: 0,
              coverageRate: 1,
              status: "priced",
              converted: false,
            },
            cny: {
              amount: null,
              pricedTokens: 0,
              unpricedTokens: 100,
              coverageRate: null,
              status: "unpriced",
              converted: false,
            },
          },
        },
      ],
      total: {
        hasSamples: true,
        tokenUsage: 100,
        usd: {
          amount: "1",
          pricedTokens: 100,
          unpricedTokens: 0,
          coverageRate: 1,
          status: "priced",
          converted: false,
        },
        cny: {
          amount: null,
          pricedTokens: 0,
          unpricedTokens: 100,
          coverageRate: null,
          status: "unpriced",
          converted: false,
        },
      },
      state: "hasSamples",
    };
    const restore = override({
      usage_grouped_costs: () => Promise.resolve(groupedCostsOf(GROUPS, PRICING_FRESH)),
      usage_cost_trend: () => Promise.resolve(usdOnly),
      usage_pricing_get: () => Promise.resolve(PRICING_FRESH),
      usage_billing_get: () => Promise.resolve(BILLING),
    });
    render(wrap(<CardHarness initialOpen />));
    fireEvent.click(screen.getByTestId("usage-cost-table-currency-usd"));
    expect(await screen.findByTestId("usage-cost-trend-svg")).toBeTruthy();
    expect(screen.queryByTestId("usage-cost-trend-empty")).toBeNull();
    // USD 有价、CNY 全 null：切 CNY 不得继续画空 USD 柱
    fireEvent.click(screen.getByTestId("usage-cost-table-currency-cny"));
    await waitFor(() =>
      expect(screen.getByTestId("usage-cost-trend-empty")).toHaveTextContent(
        tf("usage.cost.trend.allUnpriced")
      )
    );
    expect(screen.queryByTestId("usage-cost-trend-svg")).toBeNull();
    restore();
    cleanup();

    // 反向：CNY 已估、USD 全缺价
    const cnyOnly: UsageCostTrend = (() => {
      const usd = {
        amount: null,
        pricedTokens: 0,
        unpricedTokens: 100,
        coverageRate: null,
        status: "unpriced" as const,
        converted: false,
      };
      const cny = {
        amount: "7.2",
        pricedTokens: 100,
        unpricedTokens: 0,
        coverageRate: 1,
        status: "priced" as const,
        converted: true,
      };
      return {
        ...base,
        buckets: [
          {
            key: "2026-12-09T10",
            label: "10:00",
            total: { hasSamples: true, tokenUsage: 100, usd, cny },
          },
        ],
        total: { hasSamples: true, tokenUsage: 100, usd, cny },
        state: "hasSamples",
      };
    })();
    const restore2 = override({
      usage_grouped_costs: () => Promise.resolve(groupedCostsOf(GROUPS, PRICING_FRESH)),
      usage_cost_trend: () => Promise.resolve(cnyOnly),
      usage_pricing_get: () => Promise.resolve(PRICING_FRESH),
      usage_billing_get: () => Promise.resolve(BILLING),
    });
    render(wrap(<CardHarness initialOpen />));
    fireEvent.click(screen.getByTestId("usage-cost-table-currency-usd"));
    await waitFor(() =>
      expect(screen.getByTestId("usage-cost-trend-empty")).toHaveTextContent(
        tf("usage.cost.trend.allUnpriced")
      )
    );
    fireEvent.click(screen.getByTestId("usage-cost-table-currency-cny"));
    expect(await screen.findByTestId("usage-cost-trend-svg")).toBeTruthy();
    restore2();
    cleanup();

    // 零价仍有效：当前币种 amount='0' 有样本 → 画零桶，另一币种 null 不影响
    const zeroUsd: UsageCostTrend = (() => {
      const usd = {
        amount: "0",
        pricedTokens: 100,
        unpricedTokens: 0,
        coverageRate: 1,
        status: "priced" as const,
        converted: false,
      };
      const cny = {
        amount: null,
        pricedTokens: 0,
        unpricedTokens: 100,
        coverageRate: null,
        status: "unpriced" as const,
        converted: false,
      };
      return {
        ...base,
        buckets: [
          {
            key: "2026-12-09T10",
            label: "10:00",
            total: { hasSamples: true, tokenUsage: 100, usd, cny },
          },
        ],
        total: { hasSamples: true, tokenUsage: 100, usd, cny },
        state: "hasSamples",
      };
    })();
    const restore3 = override({
      usage_grouped_costs: () => Promise.resolve(groupedCostsOf(GROUPS, PRICING_FRESH)),
      usage_cost_trend: () => Promise.resolve(zeroUsd),
      usage_pricing_get: () => Promise.resolve(PRICING_FRESH),
      usage_billing_get: () => Promise.resolve(BILLING),
    });
    render(wrap(<CardHarness initialOpen />));
    fireEvent.click(screen.getByTestId("usage-cost-table-currency-usd"));
    expect(await screen.findByTestId("usage-cost-trend-svg")).toBeTruthy();
    fireEvent.click(screen.getByTestId("usage-cost-table-currency-cny"));
    await waitFor(() =>
      expect(screen.getByTestId("usage-cost-trend-empty")).toHaveTextContent(
        tf("usage.cost.trend.allUnpriced")
      )
    );
    restore3();
  });
});
