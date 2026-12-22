// Task 5 · V2 身份/Token IPC 包装（src/lib/api/usageV2.ts）的行为锁。
// 锁三件事：命令名逐字、参数键（camelCase）逐字、返回形状来自同源 mock 夹具。
import { beforeEach, describe, expect, it } from "vitest";
import { tauriInvokeMock } from "../msw/tauriMocks";
import {
  usageBillingCommit,
  usageBillingGet,
  usageBillingPreview,
  usageBillingUndo,
  usageChannelOptions,
  usageCostExportCsv,
  usageCostTrend,
  usageCosts,
  usageDistribution,
  usageGroupedCosts,
  usageGroupedTrend,
  usageIdentities,
  usagePricingGet,
  usagePricingCatalog,
  usageModelDisplayNameSet,
  usageObservedEntriesGet,
  usagePricingAutoMatch,
  usagePricingCatalogSearch,
  usagePricingIdentitySet,
  usagePricingOverrideDelete,
  usagePricingOverridesGet,
  usagePricingOverrideSet,
  usagePricingQuoteGet,
  usagePricingRefresh,
  usagePricingSetEnabled,
  usageProviderAliasDelete,
  usageProviderAliasesGet,
  usageProviderAliasUpsert,
  usageTrend,
} from "@/lib/api/usageV2";
import { mockBillingConfig, resetUsageV2MockState } from "@/lib/usage/mockFixtures";
import type { UsageRange } from "@/types/usage";
import type {
  BillingConfig,
  PriceOverrideRequest,
  ProviderAliasRule,
  TrendSelection,
  UsageCostTrend,
} from "@/types/usageV2";

const TODAY: UsageRange = { preset: "today" };
const LAST7D: UsageRange = { preset: "last7d" };
const LAST30D: UsageRange = { preset: "last30d" };
const ALL: TrendSelection = { scope: "all" };
const TOOL: TrendSelection = { scope: "tool", selectedId: "codex" };

function invocations(): Array<[string, string[]]> {
  return tauriInvokeMock.mock.calls.map(([cmd, args]): [string, string[]] => [
    cmd,
    Object.keys((args ?? {}) as Record<string, unknown>).sort(),
  ]);
}

beforeEach(() => {
  tauriInvokeMock.mockClear();
  resetUsageV2MockState();
});

describe("V2 IPC 包装（src/lib/api/usageV2.ts）", () => {
  it("1. 七条命令名与参数键逐字对齐，返回契约形状", async () => {
    const initial = await usageBillingGet();
    expect(initial.revision).toBe(0);
    expect(initial.profiles).toEqual([]);
    expect(initial.rules).toEqual([]);
    expect(initial.pricingRules).toEqual([]);

    const candidate = mockBillingConfig();
    const preview = await usageBillingPreview(candidate, LAST7D);
    expect(preview.baseRevision).toBe(0);
    expect(preview.candidate.revision).toBe(1);
    expect(Array.isArray(preview.matchedIdentities)).toBe(true);
    expect(preview.matchedTokens).toBeGreaterThanOrEqual(0);

    const revision = await usageBillingCommit({ expectedRevision: 0, candidate });
    expect(revision.revision).toBe(1);

    const undone = await usageBillingUndo(1, 0);
    expect(undone.revision).toBe(2);

    const identities = await usageIdentities(LAST7D, { toolIds: ["codex"] });
    expect(Array.isArray(identities)).toBe(true);

    const trend = await usageTrend(LAST7D, TOOL);
    expect(Object.keys(trend).sort()).toEqual([
      "available",
      "compare",
      "hero",
      "reason",
      "selection",
      "trend",
    ]);
    expect(trend.selection).toEqual(TOOL);

    const distribution = await usageDistribution(LAST7D, "billingProfile");
    expect(Object.keys(distribution).sort()).toEqual(["groupBy", "rows"]);
    expect(distribution.groupBy).toBe("billingProfile");

    expect(invocations()).toEqual([
      ["usage_billing_get", []],
      ["usage_billing_preview", ["candidate", "range"]],
      ["usage_billing_commit", ["request"]],
      ["usage_billing_undo", ["expectedRevision", "targetRevision"]],
      ["usage_identities", ["filters", "range"]],
      ["usage_trend", ["range", "selection"]],
      ["usage_distribution", ["groupBy", "range"]],
    ]);
  });

  it("2. 趋势只向 usage_trend 传局部 selection，不碰旧 dashboard 命令", async () => {
    await usageTrend(TODAY, ALL);
    await usageTrend(TODAY, TOOL);
    const calls = tauriInvokeMock.mock.calls.filter(([cmd]) => cmd === "usage_trend");
    expect(calls).toHaveLength(2);
    for (const [, args] of calls) {
      expect(Object.keys(args as Record<string, unknown>).sort()).toEqual(["range", "selection"]);
    }
    expect(tauriInvokeMock.mock.calls.some(([cmd]) => cmd === "usage_dashboard")).toBe(false);
  });

  it("3. 旧 expectedRevision 被拒绝，detail 逐字为 billing revision conflict", async () => {
    const candidate = mockBillingConfig();
    await usageBillingCommit({ expectedRevision: 0, candidate });
    await expect(usageBillingCommit({ expectedRevision: 0, candidate })).rejects.toMatchObject({
      code: "usage-settings-invalid",
      detail: "billing revision conflict",
    });
  });

  it("4. 同一份夹具在两条 mock 路径上形状一致（billing get 单调递增）", async () => {
    const before = await usageBillingGet();
    const committed = await usageBillingCommit({
      expectedRevision: before.revision,
      candidate: mockBillingConfig(),
    });
    const after = await usageBillingGet();
    expect(after.revision).toBe(committed.revision);
    expect(after.revision).toBe(before.revision + 1);
  });

  it("5. 后 5 条定价/费用命令名、参数与 CostRow 形状", async () => {
    const pricing = await usagePricingGet();
    expect(Object.keys(pricing).sort()).toEqual([
      "enabled",
      "fetchedAt",
      "fxFallback",
      "fxFetchedAt",
      "fxRate",
      "fxSource",
      "lastError",
      "refreshing",
      "snapshotId",
      "stale",
    ]);
    const enabled = await usagePricingSetEnabled(true);
    expect(enabled.enabled).toBe(true);
    const refreshed = await usagePricingRefresh();
    expect(refreshed.enabled).toBe(true);

    const costs = await usageCosts(LAST7D, "7.2");
    expect(Object.keys(costs).sort()).toEqual([
      "fxFallback",
      "fxFetchedAt",
      "fxRate",
      "fxSource",
      "pricing",
      "range",
      "rows",
    ]);
    expect(costs.rows.length).toBeGreaterThan(0);
    for (const row of costs.rows) {
      expect(Object.keys(row).sort()).toEqual([
        "attributionKind",
        "billingProfileId",
        "cacheHitRate",
        "channelKey",
        "channelKind",
        "cnyConverted",
        "components",
        "coverageRate",
        "coverageRateCny",
        "displayModelName",
        "displayProvider",
        "estimatedCny",
        "estimatedUsd",
        "hasEmptyProvider",
        "identity",
        "key",
        "normalizedModelId",
        "observedProviders",
        "priceOverride",
        "priceRuleKind",
        "priceUpdatedAt",
        "pricedTokens",
        "pricedTokensCny",
        "pricingBasis",
        "pricingReference",
        "pricingReleaseDate",
        "pricingSnapshotId",
        "reasons",
        "sourceIds",
        "status",
        "statusCny",
        "timeBreakdown",
        "tokenUsage",
        "unpricedTokens",
        "unpricedTokensCny",
        "usdConverted",
      ]);
      expect("totalCost" in row).toBe(false);
      // 规则形态三值；分时行才带 Token 分布（固定价/未匹配为 null）
      expect(["none", "fixed", "time"]).toContain(row.priceRuleKind);
      expect(
        row.timeBreakdown === null ||
          (typeof row.timeBreakdown.peakTokens === "number" &&
            typeof row.timeBreakdown.offpeakTokens === "number" &&
            typeof row.timeBreakdown.dailyFallbackTokens === "number")
      ).toBe(true);
      expect(row.estimatedUsd === null || typeof row.estimatedUsd === "string").toBe(true);
      expect(row.estimatedCny === null || typeof row.estimatedCny === "string").toBe(true);
      expect(typeof row.usdConverted).toBe("boolean");
      expect(typeof row.cnyConverted).toBe("boolean");
      expect(["priced", "partial", "unpriced"]).toContain(row.statusCny);
      expect(row.pricingSnapshotId === null || typeof row.pricingSnapshotId === "string").toBe(
        true
      );
      expect(row.coverageRate === null || (row.coverageRate >= 0 && row.coverageRate <= 1)).toBe(
        true
      );
      expect(
        row.coverageRateCny === null || (row.coverageRateCny >= 0 && row.coverageRateCny <= 1)
      ).toBe(true);
      expect(Object.keys(row.components).sort()).toEqual([
        "cacheRead",
        "cacheWrite",
        "input",
        "output",
      ]);
      for (const component of Object.values(row.components)) {
        if (component === null) continue;
        expect(Object.keys(component).sort()).toEqual([
          "cnyConverted",
          "estimatedCny",
          "estimatedUsd",
          "tokens",
          "unitCnyPerMillion",
          "unitUsdPerMillion",
          "usdConverted",
        ]);
        expect(typeof component.usdConverted).toBe("boolean");
        expect(typeof component.cnyConverted).toBe("boolean");
      }
    }
    // 夹具必须同时覆盖 priced / partial / unpriced 与 null 金额。
    expect(new Set(costs.rows.map((row) => row.status))).toEqual(
      new Set(["priced", "partial", "unpriced"])
    );
    expect(costs.rows.some((row) => row.estimatedUsd === null)).toBe(true);
    expect(costs.rows.some((row) => row.coverageRate === null)).toBe(true);
    // 夹具覆盖固定价形态（gpt-5 有覆盖价）与无规则形态；分时行由 UI 单测本地构造
    expect(costs.rows.find((row) => row.normalizedModelId === "gpt-5")?.priceRuleKind).toBe(
      "fixed"
    );
    expect(costs.rows.some((row) => row.priceRuleKind === "none")).toBe(true);

    const csv = await usageCostExportCsv(LAST7D);
    expect(csv.split("\n")[0]).toBe(
      "billing_profile_id,billing_profile_name,source_ids,observed_provider,model_id,attribution_kind,token_usage,estimated_usd,status,priced_tokens,unpriced_tokens,coverage_rate,pricing_provider,pricing_model,pricing_snapshot_id,pricing_basis,price_updated_at,channel_key,channel_kind,display_provider,normalized_model_id,pricing_release_date,price_override,price_rule_kind,display_model_name"
    );
    expect(csv.toLowerCase()).not.toContain("total");

    expect(invocations()).toEqual([
      ["usage_pricing_get", []],
      ["usage_pricing_set_enabled", ["enabled"]],
      ["usage_pricing_refresh", []],
      ["usage_costs", ["fallbackRate", "range"]],
      ["usage_cost_export_csv", ["range"]],
    ]);
  });

  it("5b. 定价 stale 不含 enabled：enable→refresh→disable 后 stale=false", async () => {
    // 起始无 active 快照 ⇒ stale
    expect((await usagePricingGet()).stale).toBe(true);

    // 开启只切开关，不伪造快照（真实后端只触发后台刷新）
    const enabled = await usagePricingSetEnabled(true);
    expect(enabled.enabled).toBe(true);
    expect(enabled.stale).toBe(true);
    expect(enabled.snapshotId).toBeNull();

    const refreshed = await usagePricingRefresh();
    expect(refreshed.enabled).toBe(true);
    expect(refreshed.stale).toBe(false);
    expect(refreshed.snapshotId).not.toBeNull();

    // 停用不影响快照新鲜度：stale 仍为 false（真实 status 不以 enabled 参与 stale）
    const disabled = await usagePricingSetEnabled(false);
    expect(disabled.enabled).toBe(false);
    expect(disabled.stale).toBe(false);
    expect(disabled.snapshotId).toBe(refreshed.snapshotId);
  });

  it("5c. 目录搜索命令：参数 query/limit、无快照空数组、大小写不敏感与条目形状", async () => {
    // 无快照：空数组（前端用 usage_pricing_get 区分“无快照”）
    expect(await usagePricingCatalog("deepseek", 20)).toEqual([]);

    await usagePricingSetEnabled(true);
    await usagePricingRefresh();

    const entries = await usagePricingCatalog("DEEPSEEK", 20);
    expect(entries).toHaveLength(1);
    expect(Object.keys(entries[0]).sort()).toEqual([
      "conditional",
      "curatedKind",
      "hasRates",
      "modelId",
      "providerId",
      "releaseDate",
    ]);
    expect(entries[0]).toMatchObject({
      providerId: "ollama-cloud",
      modelId: "deepseek-v4.1-flash",
      hasRates: true,
      conditional: false,
    });

    const all = await usagePricingCatalog("", 2);
    expect(all).toHaveLength(2);
    expect(all.map((entry) => entry.providerId)).toEqual(["ollama-cloud", "ollama-cloud"]);

    const calls = tauriInvokeMock.mock.calls.filter(([cmd]) => cmd === "usage_pricing_catalog");
    expect(calls[calls.length - 1][1]).toEqual({ query: "", limit: 2 });
  });

  it("6. mock undo 恢复历史内容，缺失目标按契约拒绝", async () => {
    const profile = (id: string) => ({
      id,
      name: `Profile ${id}`,
      kind: "api",
      note: "",
      archived: false,
    });
    const candidate = (ids: string[]): BillingConfig => ({
      revision: 0,
      profiles: ids.map(profile),
      rules: [],
      pricingRules: [],
    });

    await usageBillingCommit({ expectedRevision: 0, candidate: candidate(["A"]) });
    await usageBillingCommit({
      expectedRevision: 1,
      candidate: candidate(["A", "B"]),
    });
    expect((await usageBillingGet()).profiles.map((item) => item.id)).toEqual(["A", "B"]);

    const undone = await usageBillingUndo(2, 1);
    expect(undone.revision).toBe(3);
    const restored = await usageBillingGet();
    expect(restored.profiles.map((item) => item.id)).toEqual(["A"]);

    await expect(usageBillingUndo(3, 99)).rejects.toMatchObject({
      code: "usage-settings-invalid",
      detail: "billing revision not found: 99",
    });
  });

  it("7. 七条别名/渠道/覆盖价命令名、参数键与返回形状逐字对齐", async () => {
    const initial = await usageProviderAliasesGet();
    expect(Object.keys(initial)).toEqual(["aliases"]);
    expect(initial.aliases).toHaveLength(2);
    for (const rule of initial.aliases) {
      expect(Object.keys(rule).sort()).toEqual([
        "displayName",
        "id",
        "kind",
        "modelId",
        "provider",
        "sourceId",
      ]);
      expect(["provider", "toolModel"]).toContain(rule.kind);
    }

    const added: ProviderAliasRule = {
      id: "alias-openai",
      kind: "provider",
      provider: "openai",
      sourceId: null,
      modelId: null,
      displayName: "OpenAI",
    };
    const afterAdd = await usageProviderAliasUpsert(added);
    expect(afterAdd.aliases).toHaveLength(3);
    expect(afterAdd.aliases.find((rule) => rule.id === "alias-openai")).toEqual(added);

    // 同 id 是覆盖式更新（不是重复键）
    const edited = await usageProviderAliasUpsert({ ...added, displayName: "OpenAI API" });
    expect(edited.aliases.find((rule) => rule.id === "alias-openai")?.displayName).toBe(
      "OpenAI API"
    );

    // 目标键被另一条规则占用 → 拒绝，且不静默合并
    await expect(
      usageProviderAliasUpsert({ ...added, id: "alias-openai-copy" })
    ).rejects.toMatchObject({
      code: "usage-settings-invalid",
      detail: "provider alias key already exists: provider:openai",
    });

    const afterDelete = await usageProviderAliasDelete("alias-openai");
    expect(afterDelete.aliases.map((rule) => rule.id)).not.toContain("alias-openai");
    // 不存在的 id 是幂等空操作
    const afterNoop = await usageProviderAliasDelete("alias-does-not-exist");
    expect(afterNoop).toEqual(afterDelete);

    const options = await usageChannelOptions(TODAY);
    expect(options.length).toBeGreaterThan(0);
    for (const option of options) {
      expect(Object.keys(option).sort()).toEqual([
        "billingProfileId",
        "key",
        "kind",
        "label",
        "tokenUsage",
      ]);
      expect(["billingProfile", "alias", "provider"]).toContain(option.kind);
      expect(option.key.includes(":")).toBe(true);
    }

    const overridesBefore = await usagePricingOverridesGet();
    expect(overridesBefore.length).toBeGreaterThan(0);
    for (const view of overridesBefore) {
      expect(Object.keys(view).sort()).toEqual([
        "cacheRead",
        "cacheWrite",
        "currency",
        "input",
        "normalizedModelId",
        "output",
        "releaseDate",
        "snapshotDate",
        "sourceModel",
        "sourceProvider",
        "timeRule",
        "updatedAt",
      ]);
      expect(typeof view.updatedAt).toBe("number");
      expect(["USD", "CNY"]).toContain(view.currency);
    }

    const request: PriceOverrideRequest = {
      normalizedModelId: "GPT-5",
      currency: "USD",
      input: "2.5",
      cacheRead: null,
      cacheWrite: null,
      output: null,
    };
    const afterSet = await usagePricingOverrideSet(request);
    const updated = afterSet.find((view) => view.normalizedModelId === "gpt-5");
    expect(updated?.input).toBe("2.5");
    // 币种随请求透传（覆盖价按所选币种存储，显示另一币种时按当日汇率换算）
    expect(updated?.currency).toBe("USD");
    // 未覆盖的分量必须显式为 null，不得残留旧值
    expect(updated?.output).toBeNull();
    expect(updated?.cacheRead).toBeNull();
    expect(updated?.cacheWrite).toBeNull();

    await expect(
      usagePricingOverrideSet({
        normalizedModelId: "gpt-5",
        currency: "USD",
        input: null,
        cacheRead: null,
        cacheWrite: null,
        output: null,
      })
    ).rejects.toMatchObject({
      code: "usage-settings-invalid",
      detail: "price override must set at least one rate",
    });
    await expect(
      usagePricingOverrideSet({
        normalizedModelId: "gpt-5",
        currency: "CNY",
        input: "abc",
        cacheRead: null,
        cacheWrite: null,
        output: null,
      })
    ).rejects.toMatchObject({
      code: "usage-settings-invalid",
      detail: "price override rate is invalid: input",
    });

    const afterOverrideDelete = await usagePricingOverrideDelete("gpt-5");
    expect(afterOverrideDelete.map((view) => view.normalizedModelId)).not.toContain("gpt-5");

    expect(invocations()).toEqual([
      ["usage_provider_aliases_get", []],
      ["usage_provider_alias_upsert", ["rule"]],
      ["usage_provider_alias_upsert", ["rule"]],
      ["usage_provider_alias_upsert", ["rule"]],
      ["usage_provider_alias_delete", ["id"]],
      ["usage_provider_alias_delete", ["id"]],
      ["usage_channel_options", ["range"]],
      ["usage_pricing_overrides_get", []],
      ["usage_pricing_override_set", ["request"]],
      ["usage_pricing_override_set", ["request"]],
      ["usage_pricing_override_set", ["request"]],
      ["usage_pricing_override_delete", ["normalizedModelId"]],
    ]);
  });

  it("5b. 分时规则随 request.timeRule 透传，固定价显式 null", async () => {
    // 固定价：timeRule = null（wire 上仍是显式键，与 Rust Option 序列化一致）
    const fixed = await usagePricingOverrideSet({
      normalizedModelId: "glm-5.3",
      currency: "USD",
      input: "2",
      cacheRead: null,
      cacheWrite: null,
      output: "8",
      timeRule: null,
    });
    expect(fixed.find((view) => view.normalizedModelId === "glm-5-3")?.timeRule).toBeNull();

    // 分时价：高峰四价 + 时区/窗口/低谷四价原样往返
    const timeRule = {
      timezone: "asiaShanghai" as const,
      windows: [
        { start: "09:00", end: "12:00" },
        { start: "22:00", end: "02:00" },
      ],
      offpeakInput: "1",
      offpeakCacheRead: "0.1",
      offpeakCacheWrite: null,
      offpeakOutput: "4",
    };
    const afterSet = await usagePricingOverrideSet({
      normalizedModelId: "glm-5.3",
      currency: "USD",
      input: "2",
      cacheRead: null,
      cacheWrite: null,
      output: "8",
      timeRule,
    });
    const view = afterSet.find((item) => item.normalizedModelId === "glm-5-3");
    expect(view?.timeRule).toEqual(timeRule);

    await usagePricingOverrideDelete("glm-5.3");
  });

  it("8. 六条观察条目/模型配置/精选目录命令名、参数键与返回形状逐字对齐", async () => {
    // 观察条目 get：夹具含非空 provider、历史 provider、多工具同显示名、空 provider 条目。
    const entries = await usageObservedEntriesGet();
    expect(entries.length).toBe(4);
    for (const entry of entries) {
      expect(Object.keys(entry).sort()).toEqual([
        "displayModelName",
        "displayProvider",
        "modelId",
        "normalizedModelId",
        "pricingModel",
        "pricingProvider",
        "providerRaw",
        "recentTokens7d",
        "sourceId",
        "totalTokens",
      ]);
      expect(typeof entry.recentTokens7d).toBe("number");
      // 归一化模型 ID（2026-10-20 第三轮）：与后端 normalize_model_id 同口径；空模型 = 空串
      expect(typeof entry.normalizedModelId).toBe("string");
    }
    const openai = entries.find((entry) => entry.providerRaw === "openai");
    expect(openai?.displayProvider).toBe("OpenAI");
    expect(openai?.normalizedModelId).toBe("gpt-5");
    // `GLM-5.3` → `glm-5-3`（小写 + 分隔符折叠）
    const edenai = entries.find((entry) => entry.providerRaw === "edenai");
    expect(edenai?.normalizedModelId).toBe("glm-5-3");
    const workbuddy = entries.find((entry) => entry.providerRaw === null);
    expect(workbuddy?.sourceId).toBe("workbuddy");
    // 空模型的归一化键也是空串（快捷覆盖入口按它 disabled）
    expect(workbuddy?.normalizedModelId).toBe("");

    // 显示名 set：参数键 request；返回刷新后的全量列表。
    const afterDisplay = await usageModelDisplayNameSet({
      providerRaw: "openai",
      sourceId: null,
      modelId: "gpt-5",
      displayName: "我的 GPT",
    });
    expect(afterDisplay.find((entry) => entry.providerRaw === "openai")?.displayModelName).toBe(
      "我的 GPT"
    );
    // 空白显示名 = 意图为设置却给了空白 → 固定 detail 拒绝。
    await expect(
      usageModelDisplayNameSet({
        providerRaw: "openai",
        sourceId: null,
        modelId: "gpt-5",
        displayName: "   ",
      })
    ).rejects.toMatchObject({
      code: "usage-settings-invalid",
      detail: "model config display name is empty after trim",
    });
    // 幽灵身份拒绝。
    await expect(
      usageModelDisplayNameSet({
        providerRaw: "ghost",
        sourceId: null,
        modelId: "m",
        displayName: "X",
      })
    ).rejects.toMatchObject({
      code: "usage-settings-invalid",
      detail: "model config entry not observed",
    });

    // 计价身份 set：null = 清除（回 null 而不是报错）。
    const afterIdentity = await usagePricingIdentitySet({
      providerRaw: "openai",
      sourceId: null,
      modelId: "gpt-5",
      reference: { providerId: "openai", modelId: "gpt-5" },
    });
    expect(afterIdentity.find((entry) => entry.providerRaw === "openai")?.pricingProvider).toBe(
      "openai"
    );
    const cleared = await usagePricingIdentitySet({
      providerRaw: "openai",
      sourceId: null,
      modelId: "gpt-5",
      reference: null,
    });
    expect(cleared.find((entry) => entry.providerRaw === "openai")?.pricingProvider).toBeNull();

    // 作用域目录搜索：缺省 curated 只含精选条目；all 含非精选；providerCount=232。
    const curated = await usagePricingCatalogSearch("", 50);
    expect(curated.providerCount).toBe(232);
    expect(
      curated.entries.every((entry) => entry.curatedKind !== null),
      "缺省 curated 作用域只含精选条目"
    ).toBe(true);
    const all = await usagePricingCatalogSearch("gpt", 50, "all");
    expect(all.entries.some((entry) => entry.curatedKind === null)).toBe(true);
    await expect(usagePricingCatalogSearch("", 50, "everything")).rejects.toMatchObject({
      code: "usage-settings-invalid",
      detail: "pricing catalog scope is invalid",
    });

    // 自动匹配（固定精选：官方优先、OpenRouter 兜底）；与 quote 同款快照门控：无快照 ⇒ none。
    const gated = await usagePricingAutoMatch("gpt-5", "7.2");
    expect(gated.kind).toBe("none");
    expect(gated.reference).toBeNull();
    await usagePricingSetEnabled(true);
    await usagePricingRefresh();
    const matched = await usagePricingAutoMatch("gpt-5", "7.2");
    expect(matched.kind).toBe("exact");
    expect(matched.reference?.providerId).toBe("openai", "精选内官方优先");
    // OpenRouter 精选条目的 exact 同样可命中（官方优先、OpenRouter 兜底）
    const openrouterMatch = await usagePricingAutoMatch("claude-sonnet-4-5", "7.2");
    expect(openrouterMatch.kind).toBe("exact");
    expect(openrouterMatch.reference?.providerId).toBe("openrouter");
    expect(openrouterMatch.quote?.cacheRead).toBe("0.5");
    const miss = await usagePricingAutoMatch("never-matches-anything", "7.2");
    expect(miss.kind).toBe("none");
    expect(miss.reference).toBeNull();

    // 价格预览：精确键 USD 四价 + CNY 四价 + 汇率三元组 + 快照日期；无该键 ⇒ null（不是错误）。
    const quote = await usagePricingQuoteGet("openai", "gpt-5", "7.2");
    expect(quote).not.toBeNull();
    expect(Object.keys(quote as object).sort()).toEqual([
      "cacheRead",
      "cacheReadCny",
      "cacheWrite",
      "cacheWriteCny",
      "cnyConverted",
      "conditional",
      "fxFallback",
      "fxFetchedAt",
      "fxRate",
      "input",
      "inputCny",
      "output",
      "outputCny",
      "reference",
      "releaseDate",
      "snapshotDate",
    ]);
    expect(quote?.input).toBe("1.25");
    expect(quote?.inputCny).toBe("9");
    // openai/gpt-5 无原生人民币价 → CNY 四价由 USD 按 7.2 换算（cnyConverted=true）
    expect(quote?.cnyConverted).toBe(true);
    expect(quote?.fxRate).toBe("7.2");
    expect(quote?.fxFallback).toBe(false);
    expect(quote?.snapshotDate).not.toBeNull();
    const missQuote = await usagePricingQuoteGet("openai", "not-a-model", "7.2");
    expect(missQuote).toBeNull();

    expect(invocations()).toEqual([
      ["usage_observed_entries_get", []],
      ["usage_model_display_name_set", ["request"]],
      ["usage_model_display_name_set", ["request"]],
      ["usage_model_display_name_set", ["request"]],
      ["usage_pricing_identity_set", ["request"]],
      ["usage_pricing_identity_set", ["request"]],
      ["usage_pricing_catalog_search", ["limit", "query", "scope"]],
      ["usage_pricing_catalog_search", ["limit", "query", "scope"]],
      ["usage_pricing_catalog_search", ["limit", "query", "scope"]],
      ["usage_pricing_auto_match", ["fallbackRate", "modelId"]],
      ["usage_pricing_set_enabled", ["enabled"]],
      ["usage_pricing_refresh", []],
      ["usage_pricing_auto_match", ["fallbackRate", "modelId"]],
      ["usage_pricing_auto_match", ["fallbackRate", "modelId"]],
      ["usage_pricing_auto_match", ["fallbackRate", "modelId"]],
      ["usage_pricing_quote_get", ["fallbackRate", "modelId", "providerId"]],
      ["usage_pricing_quote_get", ["fallbackRate", "modelId", "providerId"]],
    ]);
  });
});

describe("Task 3 分组趋势 / 分组费用 IPC 包装", () => {
  it("9. 两条命令名与 camelCase 参数键逐字对齐，四维都可查询", async () => {
    for (const groupBy of ["model", "tool", "project", "billingProfile"] as const) {
      const trend = await usageGroupedTrend(LAST7D, groupBy);
      expect(Object.keys(trend).sort()).toEqual([
        "buckets",
        "granularity",
        "groupBy",
        "hasMeasuredTokens",
        "previousTotalTokens",
        "series",
        "totalTokens",
      ]);
      expect(trend.groupBy).toBe(groupBy);
      expect(["hour", "day"]).toContain(trend.granularity);
      expect(trend.hasMeasuredTokens).toBe(true);
      for (const series of trend.series) {
        expect(series.values).toHaveLength(trend.buckets.length);
      }

      const costs = await usageGroupedCosts(LAST7D, groupBy, "7.2");
      expect(Object.keys(costs).sort()).toEqual([
        "fxFallback",
        "fxFetchedAt",
        "fxRate",
        "fxSource",
        "groupBy",
        "groups",
        "pricing",
      ]);
      expect(costs.groupBy).toBe(groupBy);
      for (const group of costs.groups) {
        expect("total" in group).toBe(false);
      }
    }

    const calls = tauriInvokeMock.mock.calls.filter(
      ([cmd]) => cmd === "usage_grouped_trend" || cmd === "usage_grouped_costs"
    );
    expect(calls).toHaveLength(8);
    for (const [cmd, args] of calls) {
      expect(Object.keys(args as Record<string, unknown>).sort()).toEqual(
        cmd === "usage_grouped_costs" ? ["fallbackRate", "groupBy", "range"] : ["groupBy", "range"]
      );
    }
    // 不碰旧接口（不替换、不删除）
    expect(tauriInvokeMock.mock.calls.some(([cmd]) => cmd === "usage_dashboard")).toBe(false);
    expect(tauriInvokeMock.mock.calls.some(([cmd]) => cmd === "usage_collect")).toBe(false);
    expect(tauriInvokeMock.mock.calls.some(([cmd]) => cmd === "usage_pricing_refresh")).toBe(false);
  });

  it("10. 四维逐桶守恒、与同窗分布按组对账，缺价组金额为 null", async () => {
    for (const groupBy of ["model", "tool", "project", "billingProfile"] as const) {
      const trend = await usageGroupedTrend(LAST7D, groupBy);
      expect(trend.buckets.length).toBeGreaterThan(0);
      const bucketSum = trend.buckets.reduce((sum, b) => sum + b.totalTokens, 0);
      const seriesSum = trend.series.reduce((sum, s) => sum + s.totalTokens, 0);
      expect(bucketSum).toBe(trend.totalTokens);
      expect(seriesSum).toBe(trend.totalTokens);
      for (let i = 0; i < trend.buckets.length; i += 1) {
        const perBucket = trend.series.reduce((sum, s) => sum + s.values[i], 0);
        expect(perBucket).toBe(trend.buckets[i].totalTokens);
      }
      // 组 key 与同窗分布一一对应（系列合计 = 分布行 hero 值）。
      const distributions = await usageDistribution(LAST7D, groupBy);
      const seriesTotals = trend.series
        .map((s) => [s.key, s.totalTokens] as const)
        .sort((a, b) => a[0].localeCompare(b[0]));
      const distTotals = distributions.rows
        .map((r) => [r.key, r.metrics.requestTotal + r.buckets.output] as const)
        .sort((a, b) => a[0].localeCompare(b[0]));
      expect(seriesTotals).toEqual(distTotals);

      const costs = await usageGroupedCosts(LAST7D, groupBy, "7.2");
      const costTokens = costs.groups.reduce((sum, g) => sum + g.tokenUsage, 0);
      expect(costTokens).toBe(trend.totalTokens);
      for (const group of costs.groups) {
        const rowSum = group.rows.reduce((sum, row) => sum + row.tokenUsage, 0);
        expect(rowSum).toBe(group.tokenUsage);
        if (group.status === "unpriced") {
          expect(group.estimatedUsd).toBeNull();
          expect(group.estimatedCny).toBeNull();
        }
      }
    }

    // 模型维：至少六个有效模型组 + 未知模型（空串）+ 同名模型异渠道。
    const modelTrend = await usageGroupedTrend(LAST7D, "model");
    const modelIds = new Set(
      modelTrend.series
        .map((s) => s.modelId)
        .filter((id): id is string => typeof id === "string" && id !== "")
    );
    expect(modelIds.size).toBeGreaterThanOrEqual(6);
    expect(modelTrend.series.some((s) => s.modelId === "")).toBe(true);
    const gpt5 = modelTrend.series.filter((s) => s.modelId === "gpt-5");
    expect(gpt5.length).toBe(2);
    expect(new Set(gpt5.map((s) => s.channelKey))).toEqual(
      new Set(["provider:OpenAI", "provider:OpenRouter"])
    );
    // 同渠道异工具：OpenAI 渠道的 gpt-5 由 codex + claude 共同贡献。
    const openai = gpt5.find((s) => s.channelKey === "provider:OpenAI");
    expect(new Set(openai?.sourceIds)).toEqual(new Set(["codex", "claude"]));
  });

  it("11. 小时档与日档粒度跟随范围；空态/没量到/错误态形状稳定", async () => {
    const hourly = await usageGroupedTrend(TODAY, "model");
    expect(hourly.granularity).toBe("hour");
    const daily = await usageGroupedTrend(LAST30D, "model");
    expect(daily.granularity).toBe("day");
    expect(daily.buckets).toHaveLength(30);

    // 「没量到 token」：三卡统一语义——分布/趋势/费用都保留分组与请求计数，
    // 但所有 Token 量为 0，且没有任何正量（不得出现 priced / 100% / NaN）。
    localStorage.setItem("mam-mock-usage", "unmeasured");
    try {
      const unmeasuredDistribution = await usageDistribution(LAST7D, "model");
      expect(unmeasuredDistribution.rows.length).toBeGreaterThan(0);
      for (const row of unmeasuredDistribution.rows) {
        expect(row.metrics.requestTotal).toBe(0);
        expect(
          row.buckets.inputFresh +
            row.buckets.cacheRead +
            row.buckets.cacheWrite +
            row.buckets.output
        ).toBe(0);
      }
      const unmeasured = await usageGroupedTrend(LAST7D, "model");
      expect(unmeasured.series.length).toBeGreaterThan(0);
      expect(unmeasured.totalTokens).toBe(0);
      expect(unmeasured.hasMeasuredTokens).toBe(false);
      expect(unmeasured.buckets.every((bucket) => bucket.totalTokens === 0)).toBe(true);
      for (const series of unmeasured.series) {
        expect(series.totalTokens).toBe(0);
        expect(series.values.every((value) => value === 0)).toBe(true);
      }
      const unmeasuredCosts = await usageGroupedCosts(LAST7D, "model", "7.2");
      expect(unmeasuredCosts.groups.length).toBeGreaterThan(0);
      for (const group of unmeasuredCosts.groups) {
        expect(group.tokenUsage).toBe(0);
        expect(group.status).toBe("unpriced");
        expect(group.statusCny).toBe("unpriced");
        expect(group.estimatedUsd).toBeNull();
        expect(group.estimatedCny).toBeNull();
        expect(group.pricedTokens).toBe(0);
        expect(group.pricedTokensCny).toBe(0);
        expect(group.coverageRate).toBeNull();
        expect(group.coverageRateCny).toBeNull();
        // 零分母命中率：费用侧 Rust 是 `(request_total > 0).then(...)` ⇒ null；
        // 关键是不能是 NaN（旧 mock 的 0/0 会印出 NaN）。
        expect(group.cacheHitRate).toBeNull();
        for (const row of group.rows) {
          expect(row.tokenUsage).toBe(0);
          expect(row.status).toBe("unpriced");
          expect(row.estimatedUsd).toBeNull();
          expect(row.estimatedCny).toBeNull();
          expect(row.cacheHitRate).toBeNull();
        }
      }
    } finally {
      localStorage.removeItem("mam-mock-usage");
    }

    // 空态：三卡一致为空（分布也不得残留分组行/正量）。
    localStorage.setItem("mam-mock-usage", "empty");
    try {
      const emptyTrend = await usageGroupedTrend(LAST7D, "model");
      expect(emptyTrend.series).toHaveLength(0);
      expect(emptyTrend.previousTotalTokens).toBeNull();
      const emptyCosts = await usageGroupedCosts(LAST7D, "model", "7.2");
      expect(emptyCosts.groups).toHaveLength(0);
      const emptyDistribution = await usageDistribution(LAST7D, "model");
      expect(emptyDistribution.rows).toHaveLength(0);
    } finally {
      localStorage.removeItem("mam-mock-usage");
    }

    localStorage.setItem("mam-mock-usage", "error");
    try {
      await expect(usageGroupedTrend(LAST7D, "model")).rejects.toMatchObject({
        code: "usage-db-failed",
      });
      await expect(usageGroupedCosts(LAST7D, "model", "7.2")).rejects.toMatchObject({
        code: "usage-db-failed",
      });
    } finally {
      localStorage.removeItem("mam-mock-usage");
    }
  });

  it("12. custom 超 31 天保留结束端（回形 31 天），倒置返回 usage-range-invalid", async () => {
    const longRange: UsageRange = {
      preset: "custom",
      from: "2026-01-01",
      to: "2026-03-15",
    };
    const long = await usageGroupedTrend(longRange, "model");
    expect(long.granularity).toBe("day");
    expect(long.buckets).toHaveLength(31);
    // 保留结束端：最后一桶 = 请求的 to；第一桶 = to - 30 天。
    expect(long.buckets[long.buckets.length - 1].key).toBe("2026-03-15");
    expect(long.buckets[0].key).toBe("2026-02-13");

    const inverted: UsageRange = {
      preset: "custom",
      from: "2026-03-15",
      to: "2026-01-01",
    };
    await expect(usageGroupedTrend(inverted, "model")).rejects.toMatchObject({
      code: "usage-range-invalid",
    });
    await expect(usageGroupedCosts(inverted, "model", "7.2")).rejects.toMatchObject({
      code: "usage-range-invalid",
    });
  });
});

describe("Task 4 费用时序 IPC 包装", () => {
  const TOP_KEYS = [
    "buckets",
    "dailyFallback",
    "fxFallback",
    "fxFetchedAt",
    "fxRate",
    "fxSource",
    "granularity",
    "noUsableHours",
    "pricing",
    "pricingGranularity",
    "provenance",
    "series",
    "state",
    "total",
    "unplaceableTokens",
    "view",
  ];
  const VALUE_KEYS = ["cny", "hasSamples", "tokenUsage", "usd"];
  const CURRENCY_KEYS = [
    "amount",
    "converted",
    "coverageRate",
    "pricedTokens",
    "status",
    "unpricedTokens",
  ];

  it("13. 命令名与 camelCase 参数键逐字对齐，四种 view 都可查询", async () => {
    tauriInvokeMock.mockClear();
    for (const view of ["billingProfile", "model", "tool", "total"] as const) {
      const trend: UsageCostTrend = await usageCostTrend(LAST7D, view, "7.2");
      expect(Object.keys(trend).sort()).toEqual(TOP_KEYS);
      expect(trend.view).toBe(view);
      expect(["hour", "day"]).toContain(trend.granularity);
      for (const bucket of trend.buckets) {
        expect(Object.keys(bucket).sort()).toEqual(["key", "label", "total"]);
        expect(Object.keys(bucket.total).sort()).toEqual(VALUE_KEYS);
        expect(Object.keys(bucket.total.usd).sort()).toEqual(CURRENCY_KEYS);
        expect(Object.keys(bucket.total.cny).sort()).toEqual(CURRENCY_KEYS);
      }
      // total 视图无系列；其余三维 series.values 与桶等长同序。
      if (view === "total") expect(trend.series).toHaveLength(0);
      else expect(trend.series.length).toBeGreaterThan(0);
      for (const series of trend.series) {
        expect(series.values).toHaveLength(trend.buckets.length);
      }
    }
    // 不传 fallbackRate 时可省略该键。
    tauriInvokeMock.mockClear();
    await usageCostTrend(LAST7D, "model");
    const calls = tauriInvokeMock.mock.calls;
    expect(calls).toHaveLength(1);
    expect(calls[0][0]).toBe("usage_cost_trend");
    // 包装层恒定传三个 camelCase 键（省略时 fallbackRate = undefined）。
    expect(Object.keys(calls[0][1] as Record<string, unknown>).sort()).toEqual([
      "fallbackRate",
      "range",
      "view",
    ]);
    expect((calls[0][1] as { fallbackRate?: string }).fallbackRate).toBeUndefined();
  });

  it("14. 双币完整串与 null、排名反例、双端独立覆盖由同源夹具提供", async () => {
    const trend = await usageCostTrend(LAST7D, "model", "7.2");
    // 每桶总量 = 各系列该桶之和（定点用 JS number 对拍：夹具用整数微单位）。
    for (let i = 0; i < trend.buckets.length; i += 1) {
      const seriesTokens = trend.series.reduce((sum, s) => sum + s.values[i].tokenUsage, 0);
      expect(seriesTokens).toBe(trend.buckets[i].total.tokenUsage);
    }
    // 至少有价/缺价两态；缺价金额 null 不是 "0"（看组级：gpt-unpriced 全缺价）。
    const groupCurrencies = trend.series.flatMap((s) => [s.total.usd, s.total.cny]);
    expect(groupCurrencies.some((c) => c.amount === null)).toBe(true);
    expect(groupCurrencies.some((c) => c.amount !== null)).toBe(true);
    const allCurrencies = [trend.total, ...trend.buckets.map((b) => b.total)].flatMap((v) => [
      v.usd,
      v.cny,
    ]);
    expect(allCurrencies.some((c) => c.amount !== null)).toBe(true);
    // 双币独立覆盖：图与表共用计价单元；gpt-unpriced 全缺价金额 null，其它组双币均有价。
    const deepseek = trend.series.find((s) => s.modelId === "deepseek-v4.1-flash");
    expect(deepseek?.total.usd.amount).not.toBeNull();
    expect(deepseek?.total.cny.amount).not.toBeNull();
    const unpriced = trend.series.find((s) => s.modelId === "gpt-unpriced");
    expect(unpriced?.total.usd.amount).toBeNull();
    expect(unpriced?.total.cny.amount).toBeNull();
    for (const c of allCurrencies) {
      expect(["priced", "partial", "unpriced"]).toContain(c.status);
      expect(typeof c.converted).toBe("boolean");
      if (c.amount === null) expect(c.pricedTokens).toBe(0);
    }
    // 同名异来源（gpt-5 两渠道）与费用榜/ Token 榜逆序反例在场。
    const modelSeries = trend.series.filter((s) => s.modelId === "gpt-5");
    expect(modelSeries.length).toBe(2);
  });

  it("15. 空态/没量到/错误态与倒置区间稳定", async () => {
    localStorage.setItem("mam-mock-usage", "empty");
    try {
      const empty = await usageCostTrend(LAST7D, "total", "7.2");
      expect(empty.state).toBe("empty");
      expect(empty.series).toHaveLength(0);
    } finally {
      localStorage.removeItem("mam-mock-usage");
    }
    localStorage.setItem("mam-mock-usage", "error");
    try {
      await expect(usageCostTrend(LAST7D, "model", "7.2")).rejects.toMatchObject({
        code: "usage-db-failed",
      });
    } finally {
      localStorage.removeItem("mam-mock-usage");
    }
    const inverted: UsageRange = { preset: "custom", from: "2026-03-15", to: "2026-01-01" };
    await expect(usageCostTrend(inverted, "model", "7.2")).rejects.toMatchObject({
      code: "usage-range-invalid",
    });
  });
});
