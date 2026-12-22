// 用量看板 V2 冻结契约：身份与 Token 类型（本任务不声明费用/定价类型）。
// Rust 侧逐字镜像；Option 字段在 wire 上显式序列化为 null。
import type {
  UsageBuckets,
  UsageMetrics,
  UsageRange,
  UsageSourceId,
  UsageSourceKind,
  TrendPoint,
  CompareBlock,
} from "@/types/usage";

export type AttributionKind = "observed" | "userAssigned" | "unknown" | "ambiguous";
export type DistributionGroup = "billingProfile" | "tool" | "project" | "model";

/** 显示渠道类型：与账本原始身份分离，仅用于展示/筛选分类。 */
export type ChannelKind = "billingProfile" | "alias" | "provider" | "unassigned" | "ambiguous";
/** 供应商别名的两种作用域：非空 provider 精确映射 / 空 provider 的 tool+model 指派。 */
export type ProviderAliasKind = "provider" | "toolModel";

/**
 * 一条供应商别名规则。
 * - `kind="provider"`：`provider` 必填，`sourceId`/`modelId` 为 null；
 * - `kind="toolModel"`：`sourceId`/`modelId` 必填（`modelId=""` 表示未知模型），`provider` 为 null。
 */
export interface ProviderAliasRule {
  id: string;
  kind: ProviderAliasKind;
  provider: string | null;
  sourceId: UsageSourceId | null;
  modelId: string | null;
  displayName: string;
}

/** 供应商别名的完整配置（与计费配置分离，不参与 revision）。 */
export interface ProviderAliasConfig {
  aliases: ProviderAliasRule[];
}

/** 趋势筛选的渠道选项（只含可筛选的渠道类型）。 */
export interface ChannelOption {
  /** `bp:<profileId>` 或 `provider:<displayName>`。 */
  key: string;
  label: string;
  kind: ChannelKind;
  billingProfileId: string | null;
  tokenUsage: number;
}

export type TrendSelection =
  | { scope: "all" }
  | { scope: "tool"; selectedId: UsageSourceId }
  | { scope: "billingProfile"; selectedId: string }
  | { scope: "unknown"; selectedId: UsageSourceId };

export interface IdentityKey {
  sourceId: UsageSourceId;
  observedProvider: string | null;
  modelId: string;
}

export interface BillingProfile {
  id: string;
  name: string;
  kind: "officialSubscription" | "api" | "thirdPartyPlan" | "unknown";
  note: string;
  archived: boolean;
}

export interface BillingRule {
  id: string;
  identity: IdentityKey;
  match: "exact" | "prefix";
  billingProfileId: string;
  effectiveFrom: number;
  effectiveTo: number | null;
  mixed: boolean;
}

export interface PricingReference {
  providerId: string;
  modelId: string;
}

export interface PricingRule {
  id: string;
  identity: IdentityKey;
  match: "exact" | "prefix";
  reference: PricingReference;
}

export interface BillingConfig {
  revision: number;
  profiles: BillingProfile[];
  rules: BillingRule[];
  pricingRules: PricingRule[];
}

export interface Attribution {
  billingProfileId: string | null;
  attributionKind: AttributionKind;
  ruleIds: string[];
  reason: "unassigned" | "conflict" | "mixed" | "bucketBoundary" | null;
}

export interface IdentityUsage {
  identity: IdentityKey;
  sourceKind: UsageSourceKind;
  attribution: Attribution;
  buckets: UsageBuckets;
  metrics: UsageMetrics;
}

export interface DistributionRow {
  modelIds?: string[];
  displayModelName?: string | null;
  key: string;
  /** 兼容字段：渠道维度为显示名或 i18n 键；模型维度优先使用显式配置名。 */
  label: string;
  sourceIds: UsageSourceId[];
  billingProfileId: string | null;
  attributionKind: AttributionKind;
  buckets: UsageBuckets;
  metrics: UsageMetrics;
  /** 渠道稳定键；tool/project 维度为 null。 */
  channelKey: string | null;
  channelKind: ChannelKind | null;
  /** 展示用渠道名（原始 provider 经别名映射后的显示名）。 */
  displayProvider: string | null;
  /** 账本里的原始 provider（证据面，永不回写/覆盖）；仅证据唯一时为非空。 */
  observedProvider: string | null;
  /** 该分组内全部去重后的非空原始 provider（排序稳定）。 */
  observedProviders: string[];
  /**
   * 该分组是否混入了原始 provider 为空（未标注）的行。
   * 为 true 时 `observedProvider` 恒为 null（即使 `observedProviders` 只有一个非空值）。
   */
  hasEmptyProvider: boolean;
  /** 原始模型 ID（空串表示未知模型）；tool/project 维度为 null。 */
  modelId: string | null;
}

export interface UsageTrend {
  selection: TrendSelection;
  trend: TrendPoint[];
  hero: number;
  compare: CompareBlock | null;
  available: boolean;
  reason: string | null;
}

export interface UsageDistribution {
  groupBy: DistributionGroup;
  rows: DistributionRow[];
}

export interface BillingPreview {
  baseRevision: number;
  candidate: BillingConfig;
  matchedIdentities: IdentityUsage[];
  matchedTokens: number;
  ambiguousTokens: number;
  boundaryTokens: number;
}

export interface BillingCommit {
  expectedRevision: number;
  candidate: BillingConfig;
}

export interface BillingRevision {
  revision: number;
  committedAt: number;
}

// ── Task 6/9/10 费用与定价（Rust wire 逐字镜像；金额一律字符串）──────────────
export type CostStatus = "priced" | "partial" | "unpriced";
export type PricingBasis = "baseCurrent" | "insufficient" | "userOverride";

/** 覆盖价币种：按所选币种存储，显示另一币种时按当日汇率换算。 */
export type PriceCurrency = "USD" | "CNY";

/** 分时价格时区：固定预设（本地 / 中国标准时间 / UTC）。 */
export type TimePriceTimezone = "local" | "asiaShanghai" | "utc";

/** 高峰窗口；`start > end` 表示跨午夜，只支持整点（HH:00）。 */
export interface TimePriceWindow {
  start: string;
  end: string;
}

/** 分时规则：高峰四价沿用 PriceOverrideRequest 的 input/cacheRead/...。 */
export interface TimePriceRule {
  timezone: TimePriceTimezone;
  windows: TimePriceWindow[];
  offpeakInput: string | null;
  offpeakCacheRead: string | null;
  offpeakCacheWrite: string | null;
  offpeakOutput: string | null;
}

/** 用户手动覆盖价的请求：四价均可空，`null` = 不覆盖该分量；空字符串非法。 */
export interface PriceOverrideRequest {
  /** 用户输入的原始/归一化模型 ID，后端再归一化。 */
  normalizedModelId: string;
  currency: PriceCurrency;
  input: string | null;
  cacheRead: string | null;
  cacheWrite: string | null;
  output: string | null;
  /** 为空 = 固定价；非空 = 分时价（四价为高峰价）。 */
  timeRule?: TimePriceRule | null;
}

/** 用户手动覆盖价的视图：目录来源与快照日期（无目录时为 null）。 */
export interface PriceOverrideView extends PriceOverrideRequest {
  updatedAt: number;
  sourceProvider: string | null;
  sourceModel: string | null;
  releaseDate: string | null;
  snapshotDate: number | null;
}

export type PriceRuleKind = "none" | "fixed" | "time";

/** 分时价格行的 Token 分布；日聚合回退单独计入。 */
export interface TimePriceBreakdown {
  peakTokens: number;
  offpeakTokens: number;
  dailyFallbackTokens: number;
}

export interface CostComponent {
  tokens: number;
  /** USD 单价/金额（目录原生 USD，或 CNY 覆盖价按当日汇率换算）。 */
  unitUsdPerMillion: string | null;
  estimatedUsd: string | null;
  /** CNY 单价/金额（原生人民币价，或 USD 来源按当日汇率换算）。 */
  unitCnyPerMillion: string | null;
  estimatedCny: string | null;
  /** 该分量的 USD/CNY 值是否由另一币种按当日汇率换算而来（展示虚线）。 */
  usdConverted: boolean;
  cnyConverted: boolean;
}

export interface CostRow {
  key: string;
  identity: IdentityKey;
  sourceIds: UsageSourceId[];
  billingProfileId: string | null;
  attributionKind: AttributionKind;
  tokenUsage: number;
  cacheHitRate: number | null;
  estimatedUsd: string | null;
  estimatedCny: string | null;
  /** 行级金额是否含汇率换算分量（展示虚线下划线）。 */
  usdConverted: boolean;
  cnyConverted: boolean;
  status: CostStatus;
  pricedTokens: number;
  unpricedTokens: number;
  coverageRate: number | null;
  /** CNY 口径独立覆盖率（原生人民币价与 USD 目录价可用分量可能不同）。 */
  statusCny: CostStatus;
  pricedTokensCny: number;
  unpricedTokensCny: number;
  coverageRateCny: number | null;
  pricingReference: PricingReference | null;
  pricingSnapshotId: string | null;
  pricingBasis: PricingBasis;
  priceUpdatedAt: number | null;
  reasons: string[];
  components: {
    input: CostComponent | null;
    cacheRead: CostComponent | null;
    cacheWrite: CostComponent | null;
    output: CostComponent | null;
  };
  /** 显示渠道稳定键（展示分类，不得回写账本）。 */
  channelKey: string;
  channelKind: ChannelKind;
  displayProvider: string | null;
  /** 该费用行内全部去重后的非空原始 provider（排序稳定）。 */
  observedProviders: string[];
  /** 该行是否混入了原始 provider 为空（未标注）的行；为 true 时 identity.observedProvider 恒为 null。 */
  hasEmptyProvider: boolean;
  /** 自动匹配所用的归一化模型 ID（未匹配时为 null）。 */
  normalizedModelId: string | null;
  /** 选中目录条目的 releaseDate（来自 models.dev 快照）。 */
  pricingReleaseDate: string | null;
  /** 该行至少一个计费分量使用了用户覆盖价。 */
  priceOverride: boolean;
  /** 覆盖规则形态：无 / 固定 / 分时。 */
  priceRuleKind: PriceRuleKind;
  /** 分时价格行的 Token 分布；固定价或未匹配时为 null。 */
  timeBreakdown: TimePriceBreakdown | null;
  /** 行成员一致配置的自定义模型名；无人配置或成员分歧时为 null（前端回退原始模型名）。 */
  displayModelName: string | null;
}

export interface PricingStatus {
  enabled: boolean;
  snapshotId: string | null;
  fetchedAt: number | null;
  stale: boolean;
  refreshing: boolean;
  lastError: string | null;
  /** 与 active 快照一起保存的当日 USD→CNY 汇率（无快照/未取到 ⇒ null）。 */
  fxRate: string | null;
  fxFetchedAt: number | null;
  /** `"er-api"` | `"cached"` | `"settings"` | `"default"`。 */
  fxSource: string | null;
  /** true = 当前汇率不是随 active 快照取到的。 */
  fxFallback: boolean;
}

/** 定价目录搜索结果（参考 API 模型下拉自动填充）。 */
export interface PricingCatalogEntry {
  providerId: string;
  modelId: string;
  /** models.dev 的 `release_date` 原文（可能缺失）。 */
  releaseDate: string | null;
  /** 至少一个费率存在（缺价 ≠ 0 价）。 */
  hasRates: boolean;
  /** 存在无法确认的计价条件（未知 cost 键 / 非纯文本模态）。 */
  conditional: boolean;
  /** 精选来源分类："official" / "openrouter" / null（非精选，仅 scope=all 出现）。 */
  curatedKind: string | null;
}

/** 目录搜索结果（带精选作用域与来源计数；providerCount 恒为全量目录 provider 数）。 */
export interface PricingCatalogSearch {
  entries: PricingCatalogEntry[];
  providerCount: number;
}

/** 目录条目价格预览（row3 悬停价格表）；费率串为 10^-9 定点十进制文本。 */
export interface PricingQuotePreview {
  reference: PricingReference;
  /** USD 四价（目录原生，或 CNY 覆盖价按当日汇率换算）。 */
  input: string | null;
  cacheRead: string | null;
  cacheWrite: string | null;
  output: string | null;
  /** CNY 四价（原生人民币价，或 USD 来源按当日汇率换算）。 */
  inputCny: string | null;
  cacheReadCny: string | null;
  cacheWriteCny: string | null;
  outputCny: string | null;
  cnyConverted: boolean;
  releaseDate: string | null;
  conditional: boolean;
  /** = active 快照的 fetchedAt。 */
  snapshotDate: number | null;
  fxRate: string | null;
  fxFetchedAt: number | null;
  fxFallback: boolean;
}

/** 自动匹配结果（固定精选作用域：官方优先、OpenRouter 兜底）。 */
export interface PricingAutoMatch {
  kind: "exact" | "prefix" | "none";
  reference: PricingReference | null;
  quote: PricingQuotePreview | null;
}

// ── 模型条目配置（2026-10-20 计划 §2.2/§2.3）─────────────────────────────────

/** 观察条目（A 段与 B 段的共同数据源；全历史，来自 usage_daily，与查询范围无关）。 */
export interface ObservedModelEntry {
  /** null = 空 provider 条目（此时 sourceId 必有）。 */
  providerRaw: string | null;
  /** 仅空 provider 条目非空。 */
  sourceId: UsageSourceId | null;
  /** 空串 = 未知模型。 */
  modelId: string;
  /** 后端机械归一化后的模型 ID（`GLM-5.3` → `glm-5-3`；空模型为空串）。 */
  normalizedModelId: string;
  /** 别名解析结果；null = 未指定渠道（空 provider 未指派）。 */
  displayProvider: string | null;
  /** 该条目已保存的自定义模型名。 */
  displayModelName: string | null;
  /** 计价身份覆盖（成对）。 */
  pricingProvider: string | null;
  pricingModel: string | null;
  /** 全历史 requestTotal + output，用于排序。 */
  totalTokens: number;
  /** 最近 7 天（宿主本地日界，含今日）requestTotal + output，用于条目 Top10。 */
  recentTokens7d: number;
}

/** 设置自定义模型显示名的请求；displayName 为 null = 清除（回原名）。 */
export interface ModelDisplayNameRequest {
  providerRaw: string | null;
  sourceId: UsageSourceId | null;
  modelId: string;
  displayName: string | null;
}

/** 设置计价身份覆盖的请求；reference 为 null = 清除覆盖（回自动匹配）。 */
export interface PricingIdentityRequest {
  providerRaw: string | null;
  sourceId: UsageSourceId | null;
  modelId: string;
  reference: PricingReference | null;
}

export interface UsageCosts {
  range: UsageRange;
  rows: CostRow[];
  pricing: PricingStatus;
  /** 本次行金额所用的当日 USD→CNY 汇率（含 cached/default/settings 回退）。 */
  fxRate: string | null;
  fxFetchedAt: number | null;
  fxSource: string | null;
  fxFallback: boolean;
}

// ── 2026-12-09 用量看板四维：分组趋势 / 分组费用（Rust wire 逐字镜像）──────────

/** 分组趋势的桶粒度。 */
export type UsageGranularity = "hour" | "day";

/** 分组趋势的单桶总量（Token = `requestTotal + output`）。 */
export interface GroupedTrendBucket {
  key: string;
  label: string;
  totalTokens: number;
}

/**
 * 分组趋势的单条系列：组身份、展示证据与按桶对齐的 Token 值。
 * `values` 与 `buckets` 等长同序，空桶补 0；`key` 与同窗分布行完全一致。
 */
export interface GroupedTrendSeries {
  modelIds?: string[];
  displayModelName?: string | null;
  key: string;
  label: string;
  sourceIds: UsageSourceId[];
  billingProfileId: string | null;
  attributionKind: AttributionKind;
  channelKey: string | null;
  channelKind: ChannelKind | null;
  displayProvider: string | null;
  /** 该组恰好一个非空原始 provider 且不含空 provider 行时的兼容证据。 */
  observedProvider: string | null;
  /** 组内全部去重后的非空原始 provider（排序稳定）。 */
  observedProviders: string[];
  hasEmptyProvider: boolean;
  modelId: string | null;
  totalTokens: number;
  values: number[];
}

/** 四维分组多序列趋势。 */
export interface UsageGroupedTrend {
  groupBy: DistributionGroup;
  granularity: UsageGranularity;
  /** 本窗是否真有进入当前桶的非零计量行；+5/-5 相抵净额为 0 仍为 true。 */
  hasMeasuredTokens: boolean;
  /** 范围内有序桶（空桶保留，总量 0）。 */
  buckets: GroupedTrendBucket[];
  /** 按窗口 Token 合计降序、key 升序排列的全部系列。 */
  series: GroupedTrendSeries[];
  totalTokens: number;
  /** 上一等长周期 Token 合计；`null` 不只表示「无上期」，历史窗口不可比（越界/夏令时等）也是 null。 */
  previousTotalTokens: number | null;
}

/**
 * 四维分组费用的单个组。
 *
 * 组金额是该维度行自身的等效估价（成员逐条按原计价上下文估价后同币种定点相加），
 * 不是全卡合计；无已计价 Token 时金额为 `null`（缺价 ≠ 0）。
 */
export interface UsageCostGroup {
  modelIds?: string[];
  key: string;
  label: string;
  sourceIds: UsageSourceId[];
  billingProfileId: string | null;
  attributionKind: AttributionKind;
  channelKey: string | null;
  channelKind: ChannelKind | null;
  displayProvider: string | null;
  observedProvider: string | null;
  observedProviders: string[];
  hasEmptyProvider: boolean;
  modelId: string | null;
  tokenUsage: number;
  cacheHitRate: number | null;
  estimatedUsd: string | null;
  estimatedCny: string | null;
  usdConverted: boolean;
  cnyConverted: boolean;
  status: CostStatus;
  statusCny: CostStatus;
  pricedTokens: number;
  unpricedTokens: number;
  coverageRate: number | null;
  pricedTokensCny: number;
  unpricedTokensCny: number;
  coverageRateCny: number | null;
  displayModelName: string | null;
  /** 原始计价明细（每条保留自己的参考价/快照/分时分布/原因）。 */
  rows: CostRow[];
}

/** 四维分组费用结果（无任何全卡总额字段）。 */
export interface UsageGroupedCosts {
  groupBy: DistributionGroup;
  groups: UsageCostGroup[];
  pricing: PricingStatus;
  fxRate: string | null;
  fxFetchedAt: number | null;
  fxSource: string | null;
  fxFallback: boolean;
}

// ── 增量 Task 4：费用时序投影（Rust v2/model.rs CostTrend* 的逐字镜像）────────

/** 费用时序的展示视图。`total` 不是 DistributionGroup（前端独立按钮，无系列）。 */
export type CostTrendView = "billingProfile" | "model" | "tool" | "total";

/** 本次时序的实际取数来源（与费用查询的 Detail/Daily 覆盖判定一致）。 */
export type CostTrendProvenance = "detail" | "daily";

/** 关闭 / 窗口无样本 / 有样本。 */
export type CostTrendState = "closed" | "empty" | "hasSamples";

/** 单币种金额与覆盖。amount = 10^-15 定点十进制串；无已估分量时 null（不是 0）。 */
export interface CostTrendCurrency {
  amount: string | null;
  pricedTokens: number;
  unpricedTokens: number;
  coverageRate: number | null;
  status: CostStatus;
  converted: boolean;
}

/** 一个展示桶 / 组单元的样本状态与双币估价（USD、CNY 各自独立覆盖口径）。 */
export interface CostTrendValue {
  hasSamples: boolean;
  tokenUsage: number;
  usd: CostTrendCurrency;
  cny: CostTrendCurrency;
}

/** 有序唯一展示桶（空桶保留，与分组趋势同一窗口键与标签）。 */
export interface CostTrendBucket {
  key: string;
  label: string;
  total: CostTrendValue;
}

/** 费用时序的分组系列：组身份复用 distribution_slot，values 与桶等长同序。 */
export interface CostTrendSeries {
  modelIds?: string[];
  displayModelName?: string | null;
  key: string;
  label: string;
  sourceIds: UsageSourceId[];
  billingProfileId: string | null;
  attributionKind: AttributionKind;
  channelKey: string | null;
  channelKind: ChannelKind | null;
  displayProvider: string | null;
  observedProvider: string | null;
  observedProviders: string[];
  hasEmptyProvider: boolean;
  modelId: string | null;
  total: CostTrendValue;
  values: CostTrendValue[];
}

/** 新费用时序结果：按展示桶投影的双币定点金额与覆盖，不改旧费用/CSV wire。 */
export interface UsageCostTrend {
  view: CostTrendView;
  granularity: UsageGranularity;
  pricingGranularity: UsageGranularity;
  provenance: CostTrendProvenance | null;
  state: CostTrendState;
  buckets: CostTrendBucket[];
  /** 按窗口金额降序、key 升序；total 视图为空。 */
  series: CostTrendSeries[];
  total: CostTrendValue;
  noUsableHours: boolean;
  unplaceableTokens: number;
  dailyFallback: boolean;
  pricing: PricingStatus;
  fxRate: string | null;
  fxFetchedAt: number | null;
  fxSource: string | null;
  fxFallback: boolean;
}

// UsageRange 供后续 V2 查询 IPC 复用；此处只转出既有类型，不重复定义。
export type { UsageRange };
