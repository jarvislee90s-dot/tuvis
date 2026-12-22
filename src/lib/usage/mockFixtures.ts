// 用量域 mock 夹具的**单一事实源**（计划② Task 1）：`src/tauri-mock.ts`（浏览器 / Playwright）
// 与 `tests/msw/tauriMocks.ts`（vitest）共用本模块 —— 两端 mock 的形状从源头一致，
// 「双端漂移」在构造上不可能发生（门禁：tests/usage/usageMockParity.test.ts 用同一份断言跑两端）。
// 与 `src/tauri-mock.ts` 同属 dev-only 资产（本就随主包分发，仅非 Tauri 环境生效）。
// **不得引入 canvas / document 等浏览器 API**：本模块要能在纯 node 上下文里 import（Task 1 判据）；
// localStorage 只在 mockUsageMode() 里读，且做了存在性守卫——无存档（node/SSR）= 正常态。
//
// 目验四态开关（localStorage["mam-mock-usage"]，供目验空态 / 错误态 / 没量到 token 态）：
//   "empty" → 空态（**行**空数组 + 满窗口零值趋势 + collectedAt 0，绝不填零值行；见 zeroTrendOf）
//   "error" → 错误态（用量命令 reject，由两端 mock 的 case 体落地，不在本模块）
//   "unmeasured" → **没量到 token 态**（有行、计数类真值照常，四桶全零；见 zeroTokensOf）
//   其他 / 无存档 → 正常态
import type {
  TpsInstallChoice,
  TpsInstallPreview,
  TpsInstallReceipt,
  TpsPointsResult,
  TpsSelection,
  TpsSeriesKey,
  TpsSnapshotResult,
  TpsSourceState,
  TpsViewRange,
} from "@/types/tps";
import type {
  SpeedBucket,
  SpeedCapabilities,
  SpeedDashboardQuery,
  SpeedDashboardSnapshot,
  SpeedMetrics,
  SpeedRate,
  SpeedRange,
  SpeedSeriesSummary,
  SpeedSourceView,
} from "@/types/speed";
// 值导入仅限纯函数（node 上下文安全）：mock 的 series 顺序复用与后端 sort_series
// 同语义的前端实现；selection 对位复用稳定键串。
import { seriesKeyId, sortSeries } from "@/lib/speed/view";

import type {
  UsageBuckets,
  UsageCard,
  UsageCollectResult,
  UsageDashboard,
  UsageFilters,
  UsageGroupBy,
  UsageMetrics,
  UsageRange,
  UsageRecords,
  UsageRecordsGroupBy,
  UsageRow,
  UsageSettings,
  UsageSettingsPatch,
  UsageSourceId,
  UsageSourceStatus,
  TrendPoint,
} from "@/types/usage";
import type {
  AttributionKind,
  BillingCommit,
  BillingConfig,
  BillingPreview,
  BillingRevision,
  ChannelKind,
  ChannelOption,
  CostComponent,
  CostRow,
  CostStatus,
  CostTrendBucket,
  CostTrendCurrency,
  CostTrendSeries,
  CostTrendValue,
  CostTrendView,
  DistributionGroup,
  DistributionRow,
  GroupedTrendBucket,
  GroupedTrendSeries,
  IdentityKey,
  IdentityUsage,
  ModelDisplayNameRequest,
  ObservedModelEntry,
  PriceOverrideRequest,
  PriceOverrideView,
  PricingAutoMatch,
  PricingCatalogEntry,
  PricingCatalogSearch,
  PricingIdentityRequest,
  PricingQuotePreview,
  PricingStatus,
  ProviderAliasConfig,
  ProviderAliasRule,
  TrendSelection,
  UsageCostGroup,
  UsageCostTrend,
  UsageCosts,
  UsageDistribution,
  UsageGroupedCosts,
  UsageGroupedTrend,
  UsageTrend,
} from "@/types/usageV2";

/** 固定的「采集时刻」：两端深比较时唯一被抹掉的键（parity 的 stripTimestamps），故两端可同值 */
export const MOCK_USAGE_COLLECTED_AT = Date.parse("2026-10-03T14:37:00+08:00");

/**
 * 夹具的工具池（**4** 个）。契约 §2 的 `UsageGroupBy` 四值里只有这 4 个工具带数字：
 * Task 6 的 hero 期望 `2,036,981 = 1,954,268 + 82,713` 正是这 4 个工具求和
 * （ΣrequestTotal = 1,954,268、Σoutput = 82,713）。
 * 此工具池仅用于固定样例，采集状态和记录页筛选各自使用完整的来源清单。
 */
export const MOCK_USAGE_TOOL_IDS = ["claude", "codex", "zcode", "workbuddy"] as const;

/**
 * 供应商不可得时的行名 —— 必须与 Rust 的 `UNKNOWN_PROVIDER_LABEL_KEY` 逐字相同
 * （`src-tauri/src/services/usage/mod.rs`；W5：后端不硬编码中文，前端 `t(label)` 渲染）。
 * 夹具用它而不是 `"unknown"` 字面量，否则「provider 维度必须 `t(label)`」这条纪律测不到。
 */
const UNKNOWN_PROVIDER_LABEL_KEY = "usage.label.unknownProvider";

/**
 * 记录页**卡内行**的模型池：行维度**固定** =「供应商 / 模型」（D6，与卡片分组解耦）。
 * claude 卡刻意给 15 行，用于覆盖「超 12 行折叠为展开其余 N 行」分支（Task 9）。
 */
const MODEL_POOL = [
  "claude-sonnet-4-5",
  "claude-opus-4-1",
  "claude-haiku-4-5",
  "gpt-5-codex",
  "gpt-5",
  "o4-mini",
  "deepseek-v4.1-flash",
  "deepseek-v3.2",
  "glm-5.3-flash",
  "glm-4.6",
  "kimi-k2",
  "qwen3-max",
  "llama-4-405b",
  "mistral-large-3",
  "gemini-3-pro",
];

/** 每**工具**卡的行数（确定性：claude 15 行覆盖折叠分支）；按项目分组时键不命中 → 兜底 2 行 */
const ROW_COUNT: Record<string, number> = { claude: 15, codex: 4, zcode: 3, workbuddy: 1 };

/** 记录页「按项目分组」（D7）的卡片池：key = 小写规范化项目键（D21 契约口径）、label = 原文 */
const PROJECT_POOL: ReadonlyArray<{ key: string; label: string }> = [
  { key: "multiagents-manager", label: "MultiAgents-Manager" },
  { key: "dsh-foxbell-pet", label: "dsh-foxbell-pet" },
  { key: "deepseek-plugins", label: "DeepSeek-plugins" },
  { key: "prompt-lab", label: "prompt-lab" },
];

/**
 * 非 tool 维度的行名池（`mockUsageDashboard` 换键用）：按 `groupBy` 取一组确定性标签。
 * tool 维度**不在此表** —— 它直接用 `MOCK_USAGE_TOOL_IDS`（`label` = 工具 id，见 `rowOf` 注释）。
 */
const GROUP_LABELS: Record<Exclude<UsageGroupBy, "tool">, readonly string[]> = {
  project: ["MultiAgents-Manager", "dsh-foxbell-pet", "DeepSeek-plugins", "prompt-lab"],
  // ⚠️ 真机：供应商**不可得**时 `UsageRow.label` 是 **i18n 键**（Rust 侧 `UNKNOWN_PROVIDER_LABEL_KEY`，
  // 见 `src/types/usage.ts` 的 label 注释）——**不是** `"unknown"` 字面量。夹具必须带这个键，否则
  // 「provider 维度必须 `t(label)`」这条纪律永远测不到；**下标 3 必须仍是这个键**（消费方按 `i` 取）。
  provider: ["anthropic", "openai", "ollama-cloud", UNKNOWN_PROVIDER_LABEL_KEY],
  model: ["claude-sonnet-4-5", "gpt-5-codex", "glm-5.3-flash", "deepseek-v4.1-flash"],
};

/** 实际采集源（不含未归属）（`mockUsageCollect` 用；与 ① 的 parity 断言 `:97/:114` 同集合） */
const SOURCES: UsageSourceStatus["sourceId"][] = [
  "claude",
  "codex",
  "kimi",
  "opencode",
  "workbuddy",
  "zcode",
  "dsh",
  "antigravity-app",
  "antigravity-cli",
];

export type MockUsageMode = "ok" | "empty" | "error" | "unmeasured";

/**
 * 夹具四态开关。只有 `"empty"` / `"error"` / `"unmeasured"` 是特殊态；**其他值、无存档、读不到**
 * （node/SSR、隐私模式）一律按正常态 `"ok"` 处理 —— 夹具默认必须是「有数据」。
 */
export function mockUsageMode(): MockUsageMode {
  try {
    if (typeof localStorage === "undefined") return "ok";
    const v = localStorage.getItem("mam-mock-usage");
    if (v === "empty" || v === "error" || v === "unmeasured") return v;
  } catch {
    // 隐私模式下访问 localStorage 会抛：按正常态处理
  }
  return "ok";
}

/**
 * 每工具一行的确定值（测试逐值断言；dashboard 的 totals / hero 由它求和）。
 * **刻意不放展示名**（`"Claude"` 之类）：用量域的展示名唯一来源是 `usageAgentLabel`（§3.13/14），
 * 夹具里再存一份就会诱出「tool 维度 label 写成展示名」的漂移（评审修复轮 1 的缺陷本体）。
 */
const TOOL_FIXTURE: Record<
  string,
  {
    inputFresh: number;
    cacheRead: number;
    cacheWrite: number;
    output: number;
    requests: number;
    userEst: number | null;
    sourceKind: UsageRow["sourceKind"];
  }
> = {
  claude: {
    inputFresh: 344_444,
    cacheRead: 890_123,
    cacheWrite: 12_000,
    output: 45_678,
    requests: 321,
    userEst: 12_345,
    sourceKind: "inferred",
  },
  codex: {
    inputFresh: 156_789,
    cacheRead: 300_000,
    cacheWrite: 4_000,
    output: 23_456,
    requests: 88,
    userEst: 5_678,
    sourceKind: "inferred",
  },
  zcode: {
    inputFresh: 114_567,
    cacheRead: 120_000,
    cacheWrite: 0,
    output: 12_345,
    requests: 45,
    // zcode 拿不到用户文本 → userEst 为 null（不可得 ≠ 0，契约 §3 要点 2）
    userEst: null,
    sourceKind: "measured",
  },
  workbuddy: {
    inputFresh: 4_345,
    cacheRead: 8_000,
    cacheWrite: 0,
    output: 1_234,
    requests: 6,
    userEst: null,
    sourceKind: "unknown",
  },
};

/** 空态哨兵值（绝不拿它冒充「有数据」） */
const zeroBuckets = (): UsageBuckets => ({ inputFresh: 0, cacheRead: 0, cacheWrite: 0, output: 0 });
const zeroMetrics = (): UsageMetrics => ({
  requestTotal: 0,
  cacheHitRate: 0,
  userEst: null,
  requests: 0,
});

/**
 * 「没量到 token」的 metrics 清零：**token 派生位**（`requestTotal` / `cacheHitRate`）归零，
 * `requests` 等**计数类原样保留**；`userEst` **默认也原样保留** —— 它是从用户打的字估出来的
 * KEEP 类（理由见 `zeroTokensOf` 的注释），只有调用方**显式**传值时才会被改写
 * （看板档统一给非零真值 `7`；记录页卡档不动它）。
 */
function blankMetrics(m: UsageMetrics, userEst: number | null = m.userEst): UsageMetrics {
  return { ...m, requestTotal: 0, cacheHitRate: 0, userEst };
}

const sumBuckets = (list: UsageBuckets[]): UsageBuckets =>
  list.reduce(
    (a, b) => ({
      inputFresh: a.inputFresh + b.inputFresh,
      cacheRead: a.cacheRead + b.cacheRead,
      cacheWrite: a.cacheWrite + b.cacheWrite,
      output: a.output + b.output,
    }),
    zeroBuckets()
  );

/** 小时档 = last5h / today（契约 §2 2026-10-03 裁决：只有小时档算得出 `isSubagent`） */
const isHourTier = (range: UsageRange): boolean =>
  range.preset === "last5h" || range.preset === "today";

/**
 * 每工具一行。`isSubagent` 由调用方给：
 * dashboard **小时档**给真值（workbuddy 行模拟「只由子代理会话贡献」，供目验分层标记）、
 * **日档**与**记录页卡内行**算不出（行维度不带 `session_id`）→ 一律 `null`，**绝不写 `false`**。
 *
 * ⚠️ `label` 与 `key` **都是工具 id**：真机 `group_of`（`src-tauri/src/services/usage/query.rs`）的
 * `UsageGroupBy::Tool => (row.source_id.clone(), row.source_id.clone())` —— 大看板与记录页共用同一
 * 函数，两侧口径相同。**展示名不在这里**：由前端 `usageAgentLabel(label)`（= `AGENT_BADGE[id].label`）
 * 解析（§3.13/14：用量域的展示名只有这一个来源）。夹具若写成 `"Claude"` 这类展示名，
 * `usageAgentLabel("Claude")` 查不到键 → 回 `UNKNOWN_TOKEN`（`"?"`），而门禁不会红、真机不可达。
 */
function rowOf(toolId: string, isSubagent: boolean | null): UsageRow {
  const f = TOOL_FIXTURE[toolId];
  const buckets: UsageBuckets = {
    inputFresh: f.inputFresh,
    cacheRead: f.cacheRead,
    cacheWrite: f.cacheWrite,
    output: f.output,
  };
  const requestTotal = f.inputFresh + f.cacheRead + f.cacheWrite;
  return {
    key: toolId,
    label: toolId,
    buckets,
    metrics: {
      requestTotal,
      cacheHitRate: requestTotal > 0 ? f.cacheRead / requestTotal : 0,
      userEst: f.userEst,
      requests: f.requests,
    },
    sourceKind: f.sourceKind,
    isSubagent,
  };
}

/** 确定性趋势点：5h 档 5 个小时桶；当日档 9 个小时桶（06:00–14:00）；日档 n 个日桶 */
function trendOf(range: UsageRange): TrendPoint[] {
  const mk = (key: string, label: string, i: number): TrendPoint => {
    const inputFresh = 12_000 + ((i * 7_919) % 40_000);
    const cacheRead = 30_000 + ((i * 4_421) % 90_000);
    const cacheWrite = (i % 3) * 1_000;
    const output = 2_000 + ((i * 1_013) % 9_000);
    const buckets: UsageBuckets = { inputFresh, cacheRead, cacheWrite, output };
    const requestTotal = inputFresh + cacheRead + cacheWrite;
    return {
      key,
      label,
      buckets,
      metrics: {
        requestTotal,
        cacheHitRate: requestTotal > 0 ? cacheRead / requestTotal : 0,
        userEst: 300 + ((i * 137) % 900),
        requests: 4 + (i % 11),
      },
    };
  };
  if (range.preset === "last5h") {
    const hours = [9, 10, 11, 12, 13];
    return hours.map((h, i) =>
      mk(`2026-10-03T${String(h).padStart(2, "0")}`, `${String(h).padStart(2, "0")}:00`, i)
    );
  }
  if (range.preset === "today") {
    return Array.from({ length: 9 }, (_, i) => {
      const h = 6 + i;
      return mk(`2026-10-03T${String(h).padStart(2, "0")}`, `${String(h).padStart(2, "0")}:00`, i);
    });
  }
  const days = range.preset === "last7d" ? 7 : range.preset === "last30d" ? 30 : 31;
  return Array.from({ length: days }, (_, i) => {
    // ⚠️ 必须用**本地日历**推算（`new Date(2026, 9, 3)` + `setDate`），不要写成
    // `Date.parse("2026-10-03T00:00:00+08:00") - n * 86_400_000`：后者是绝对时刻，在非 +08:00
    // 的机器上经 getFullYear/getMonth/getDate 取出的会是**另一天**，让依赖 trend key 的断言
    // （跨天标签、复制文本首行、分享图头部）随机器时区变化。本地日历推算在任意时区都产出
    // 2026-09-27 … 2026-10-03，夹具因此与时区无关。
    const d = new Date(2026, 9, 3);
    d.setDate(d.getDate() - (days - 1 - i));
    const key = `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
    return mk(key, `${d.getMonth() + 1}/${d.getDate()}`, i);
  });
}

/**
 * 空窗口趋势：后端**恒按窗口枚举桶**（`src-tauri/src/services/usage/query.rs:507-524` 在
 * `resolved.cur.keys` 上逐桶 `aggregate`），空账本也出满窗口的点、只是每点全零
 * （同文件 `:1879-1915` 的断言 `assert_eq!(d.trend.len(), 13, "空数据也要出满窗口的桶")`，
 * 并注明「UI 自己判『暂无数据』」）。
 *
 * 夹具**必须**照此保真：早前的 `trend: []` 是与真机不符的旧形状——它让空态判定在夹具上
 * 「碰巧成立」（旧判据含 `trend.length === 0`）而掩盖了真机永不可达（计划② Task 15 最终修复波）。
 * 键 / 标签 / 点数全部复用 `trendOf`（只清值），故形状随档位一致，不会与真机二次漂移。
 */
function zeroTrendOf(range: UsageRange): TrendPoint[] {
  return trendOf(range).map((p) => ({
    key: p.key,
    label: p.label,
    buckets: zeroBuckets(),
    metrics: zeroMetrics(),
  }));
}

/**
 * 「**没量到 token**」形态（2026-10-06 用户裁决的目验开关 `mam-mock-usage = "unmeasured"`）。
 *
 * 真机形状 = **真空回合**：窗口里**有行**、计数类真值（requests / 会话 / turn / 报错 / 工具调用）
 * 照常有值，但**四个 token 桶全零**（用户给出的账本实测：15 行 / 50 requests，分布在
 * claude / opencode / zcode）。用户裁决：「只有是真实的数值，你才能写它的数值。如果没有产生数值，
 * 就不显示了」⇒ 这种窗口里 token 位一律 `EM_DASH`，**绝不印 0**。
 *
 * ⚠️ 与 `"empty"` 的区别必须看清（两者都由同一套 UI 判据拦住，但**判据不是同一条**）：
 *   * `"empty"`：一行都没有 ⇒ `isDashboardEmpty` 为**真** ⇒ 页面/浮窗走「暂无数据」整块空态；
 *   * 本档：**有行** ⇒ `isDashboardEmpty` 为**假**（页面照常出看板），拦 0 的是
 *     `tokenUnmeasured`（`range.ts`）——它只看四个 token 桶的和。
 *
 * `compare` 刻意**保留**（上一周期当然可以有数据）：这样「当前值没量到 ⇒ 不显示环比段」这条
 * 也能被用例锁住（否则会印出 `— ↑100.0%` 这种自相矛盾的读数）。
 */
function zeroTokensOf(d: UsageDashboard): UsageDashboard {
  // metrics 一律走 `blankMetrics` 清零；`userEst` **显式**给**非零真值 7**（不是 0、更不是 null）：
  // 它是从**用户打的字**估出来的（`collectors/{claude,codex,kimi}.rs` 三源独立估），**不是**四个
  // token 桶的派生量 ——「四桶全零」并不蕴含「用户没打字」。真机账本里就有这种行：`claude |
  // requests=1 | 四桶全零 | user_est = 7`（15 条真空回合行里有 4 条带真值）。
  //
  // 2026-10-06 **第三轮**用户裁决：`userEst` 属 KEEP 类，**不得**被「没量到 token」置空；
  // 这里刻意给**非零真值 7**（早先写 0 是为了证明「拦住它的是判据而不是 `null` 分支」，
  // 那个理由随本轮裁决作废）⇒ 用例现在能证明的是「**真值照常显示**」。
  // 「不可得 ⇒ `—`」那一支由用例**本地**构造（`userEst: null`）覆盖，不靠本档。
  const blank = (m: UsageMetrics) => blankMetrics(m, 7);
  return {
    ...d,
    rows: d.rows.map((r) => ({
      ...r,
      buckets: zeroBuckets(),
      metrics: blank(r.metrics), // requests 等计数保留真值
    })),
    totalsBuckets: zeroBuckets(),
    totals: blank(d.totals),
    hero: 0,
    trend: d.trend.map((p) => ({
      ...p,
      buckets: zeroBuckets(),
      metrics: blank(p.metrics),
    })),
    recentSession: null,
    // ⚠️ **必须是 `null`，不许"保留一个非 null 的会话再把它的值清零"**（2026-10-06 第二轮保真修复）：
    // 两种语义下都有恒等式 **四桶之和 ≥ `request_total`**（`semantics.rs`：Exclusive 下
    // `request_total = input + cache_read + cache_write`、和 = 它 + `output`；Subset 下
    // `request_total = input_raw = input_fresh + cache_read`、和 = 它 + `cache_write` + `output`）
    // ⇒ **四桶全零 ⇒ 每一行 `request_total` 都是 0** ⇒ 后端 `query.rs::recent_session_with` 的候选集
    // （要求 `request_total > 0`）**为空** ⇒ 真机在这一档**必给 `null`**。
    // 造一个非 null 的会话既违反 `recentSession.requestTotal ≤ totals.requestTotal`，也会让
    // 「浮窗行④的 token 位不许印 0」那条门控在真机上**永不可达**（= 空锁）。故这里与真机对齐。
  };
}

export function mockUsageCollect(force: boolean): UsageCollectResult {
  // ⚠️ 三条与 ① 的 parity 测试（`tests/usage/usageMockParity.test.ts:91-117`）逐字对齐的纪律：
  //  ① 成功源**不得出现 `errorCode` 键**（写 `errorCode: undefined` 同样会建键 → 断言必红）；
  //  ② 失败源的码必须在前端白名单 `KNOWN_USAGE_CODES` 内（用 ① 真实 mock 同款的 code）;
  //  ③ `totalNewRecords` **必须等于各源 `newRecords` 之和**（写死常数必红）。
  //  另：`durationMs` 分叉 force，供「前端确实把 force 传下来了」这类行为断言。
  const sources: UsageSourceStatus[] = SOURCES.map((sourceId, i) => {
    const base = { sourceId, parsedFiles: i === 1 ? 425 : 17, newRecords: i === 1 ? 35_935 : 120 };
    // 第 6 个源（zcode）固定失败：`ok=false` + 白名单内的码（W-23 失败源夹具）
    return i === 5
      ? { ...base, ok: false, errorCode: "usage-source-db-open" }
      : { ...base, ok: true };
  });
  return {
    collectedAt: MOCK_USAGE_COLLECTED_AT,
    durationMs: force ? 4_412 : 12,
    sources,
    totalNewRecords: sources.reduce((n, s) => n + s.newRecords, 0),
  };
}

export function mockUsageDashboard(range: UsageRange, groupBy: UsageGroupBy): UsageDashboard {
  const mode = mockUsageMode();
  if (mode === "empty") {
    // 空态：**行**一律空数组 + `collectedAt: 0` 哨兵（UI 显示「尚未采集」），**绝不填 0 值行**。
    // ⚠️ 趋势**不是**空数组：后端恒出满窗口的零值桶（见 `zeroTrendOf` 注释），空态判据靠
    // 「零行」而不是「零趋势点」（`isDashboardEmpty`）。
    return {
      range,
      groupBy,
      rows: [],
      totals: zeroMetrics(),
      totalsBuckets: zeroBuckets(),
      hero: 0,
      trend: zeroTrendOf(range),
      compare: null,
      recentSession: null,
      workSummary: {
        sessions: null,
        turnsPerTool: {},
        errorModel: null,
        errorTurn: null,
        errorTool: null,
        interrupted: null,
        toolCalls: null,
        toolAvgMs: null,
        topTool: null,
        topToolMs: null,
        longestTurnPerTool: {},
      },
      availability: [
        { metric: "turn", available: false, reason: "mock-empty" },
        { metric: "toolCalls", available: false, reason: "mock-empty" },
      ],
      collectedAt: 0,
    };
  }
  const hourTier = isHourTier(range);
  // 行档位与真机一致：小时档给真值、日档该位算不出 → null（见 rowOf 注释）
  //
  // ⚠️ `recentSession` 的**档位分叉**（Task 15 收口，此前是本夹具登记在案的保真缺口）：
  // 真机 `query.rs::recent_session_with` 的 `RangeGranularity::Day` 分支**直接返回 `None`**
  // ——日聚合行不带 `session_id`，照旧聚合会得到一个 `buckets` 全 0 的 `recentSession`，
  // 显示成「本会话 0」这种**看起来像真实测量值的假数字**。故日档必须给 `null`
  // （契约 `RecentSessionUsage | null` 内的正确表达），浮窗第 ④ 行随之必然空态。
  const toolRows = MOCK_USAGE_TOOL_IDS.map((toolId) =>
    rowOf(toolId, hourTier ? toolId === "workbuddy" : null)
  );
  const buckets = sumBuckets(toolRows.map((r) => r.buckets));
  const requestTotal = toolRows.reduce((s, r) => s + r.metrics.requestTotal, 0);
  const totals: UsageMetrics = {
    requestTotal,
    cacheHitRate: requestTotal > 0 ? buckets.cacheRead / requestTotal : 0,
    userEst: 18_023,
    requests: toolRows.reduce((s, r) => s + r.metrics.requests, 0),
  };
  // groupBy 非 tool 时用同一批数值换键，保证四维切换都有行可渲染（形状正确优先于语义精确）
  const rows =
    groupBy === "tool"
      ? toolRows
      : toolRows.map((r, i) => ({
          ...r,
          key: `${groupBy}-${i}`,
          label: GROUP_LABELS[groupBy][i],
        }));
  const dash: UsageDashboard = {
    range,
    groupBy,
    rows,
    totals,
    totalsBuckets: buckets,
    hero: totals.requestTotal + buckets.output,
    trend: trendOf(range),
    // 环比：上一周期完整聚合（差值全由前端算，契约 §3 要点 1 只发一次查询）
    compare: {
      prevBuckets: {
        inputFresh: Math.round(buckets.inputFresh * 0.86),
        cacheRead: Math.round(buckets.cacheRead * 0.86 * 0.712),
        cacheWrite: Math.round(buckets.cacheWrite * 0.86),
        output: Math.round(buckets.output * 0.86),
      },
      prevMetrics: {
        requestTotal: Math.round(requestTotal * 0.86),
        cacheHitRate: 0.712,
        userEst: 15_400,
        requests: Math.round(totals.requests * 0.86),
      },
    },
    recentSession: hourTier
      ? {
          sourceId: "claude",
          sessionId: "sess-recent-1",
          title: "演示会话",
          buckets: { inputFresh: 12_000, cacheRead: 45_000, cacheWrite: 0, output: 3_200 },
          metrics: {
            requestTotal: 57_000,
            cacheHitRate: 45_000 / 57_000,
            userEst: 640,
            requests: 12,
          },
        }
      : // 日档（last7d / last30d / custom）：真机恒 `null`（见函数头注释）
        null,
    workSummary: {
      sessions: 42,
      // D16：workbuddy 无回合概念 → null（UI 必须显示空态而不是 0）
      turnsPerTool: { claude: 64, codex: 3_189, zcode: 1_207, workbuddy: null },
      errorModel: 21,
      errorTurn: 8,
      // opencode 工具级不可得 → 契约层用统一数字示例，逐源缺失由 availability.perSource 表达
      errorTool: 343,
      interrupted: 344,
      toolCalls: 41_412,
      toolAvgMs: 79,
      topTool: { name: "Bash", count: 12_004 },
      topToolMs: { name: "Bash", ms: 1_864_000 },
      longestTurnPerTool: {
        claude: { p50: 24_400, max: 4_247_097 },
        codex: { p50: 79_000, max: 33_637_458 },
        zcode: { p50: 310_607, max: 50_311_958 },
        workbuddy: null,
      },
    },
    availability: [
      // 指标级 available=false 表示「所有源都不可得」（本机实测无此情形，保留为防御分支，
      // 由 Task 8 的定向单测覆盖）；逐源不可得一律用 perSource 表达（D16/D19）。
      // ⚠️ **逐源缺口照 `src-tauri/src/services/usage/caps.rs` 的真值表**（修复轮 2，B-5）：
      //   真机 `availability_table()` 的 `per` 闭包对 `UsageSourceId::ALL` **全量来源**建映射、
      //   且挂在**每一个**指标上（`query.rs:362-375`）⇒ **四层报错行都有缺口**：
      //     errorModel ← workbuddy.error_model=false；errorTurn ← claude + workbuddy.error_turn=false；
      //     errorTool ← opencode.error_tool=false；interrupted ← kimi.interrupted=false。
      //   本夹具照仓内既有约定**只列值为 `false` 的源**（不铺全量映射）。
      { metric: "turn", available: true, perSource: { workbuddy: false } },
      { metric: "longestTurn", available: true, perSource: { workbuddy: false } },
      { metric: "userEst", available: true, perSource: { zcode: false, workbuddy: false } },
      { metric: "toolCalls", available: true },
      { metric: "errorModel", available: true, perSource: { workbuddy: false } },
      { metric: "errorTurn", available: true, perSource: { claude: false, workbuddy: false } },
      { metric: "errorTool", available: true, perSource: { opencode: false } },
      { metric: "interrupted", available: true, perSource: { kimi: false } },
    ],
    collectedAt: MOCK_USAGE_COLLECTED_AT,
  };
  // 目验「没量到 token」态（见 `zeroTokensOf` 的长注释）：**有行**、计数类真值照常，四桶全零。
  return mode === "unmeasured" ? zeroTokensOf(dash) : dash;
}

/**
 * 「没量到 token」里**一张 `UsageCard`**（记录页目验态；与 `zeroTokensOf` 同源）：
 * 卡片与**卡内行**的 token 数字清零，**计数类保留**（`requests` / `userEst` 不动——它们是真值）。
 *
 * 为什么记录页要**逐卡**而不是用窗口级判据：记录页拿到的是「每工具/每项目一卡」，
 * 一行都没有的卡与「有行但没量到 token」的卡是两回事（后者真机可达：某工具只落了**真空回合**行）。
 * 两个判据见 `range.ts::{tokenUnmeasured, cardTokenUnmeasured}`。
 */
function zeroCardTokens(card: UsageCard): UsageCard {
  const blank = <T extends { buckets: UsageBuckets; metrics: UsageMetrics }>(x: T): T => ({
    ...x,
    buckets: zeroBuckets(),
    // `userEst` 不传 ⇒ 原样保留（卡档不统一改写成 7，见 `blankMetrics` 的注释）
    metrics: blankMetrics(x.metrics),
  });
  return { ...blank(card), rows: card.rows.map(blank) };
}

export function mockUsageRecords(
  range: UsageRange,
  groupBy: UsageRecordsGroupBy,
  filters: UsageFilters
): UsageRecords {
  // 卡片分组 = groupBy（D7）："tool" → 每工具一卡（D6 默认）；"project" → 每项目一卡。
  // 契约 `UsageCard` 的字段名沿用 toolId / toolLabel —— 语义是**当前卡片分组键**的 key / 显示名。
  // 卡内每行**固定**为「供应商 / 模型」组合（D6）：与卡片分组解耦，故行标签恒取 MODEL_POOL。
  // 空态必须**整条记录也为空**：只让 dashboard 空、卡片池照旧非零，会让记录页的
  // `cards.length === 0` 分支永远不成立 → 空态永不存在（Task 9 的空态用例必红）。
  // 契约口径：无数据一律空数组 + availability 说明，绝不填 0（与 mockUsageDashboard 空态同源）。
  const mode = mockUsageMode();
  if (mode === "empty") {
    return { range, groupBy, cards: [], availability: [], collectedAt: 0 };
  }
  const dash = mockUsageDashboard(range, groupBy);
  // toolIds 筛选只在「按工具」分组时决定卡片集合；「按项目」分组时卡片集合由项目池决定
  // （真实后端会按筛选后的记录重算项目卡片，mock 不做二次模拟——口径由联调清单目验）
  const keep = (toolId: string) =>
    !filters.toolIds || filters.toolIds.length === 0 || filters.toolIds.includes(toolId);
  const groups =
    groupBy === "project"
      ? PROJECT_POOL.map((p, i) => ({
          key: p.key,
          label: p.label,
          base: rowOf(MOCK_USAGE_TOOL_IDS[i % MOCK_USAGE_TOOL_IDS.length], null),
        }))
      : MOCK_USAGE_TOOL_IDS.filter(keep).map((toolId) => ({
          key: toolId,
          // ⚠️ 真机 `groupBy="tool"` 时 **`toolLabel` = 工具 id**（`query.rs` 的
          // `(r.source_id.clone(), r.source_id.clone())`，展示名由前端 `usageAgentLabel` 解析）
          // ——夹具必须同样是 id，否则「卡片标题走工具展示名」这条纪律测不到（Task 9）。
          label: toolId,
          base: rowOf(toolId, null),
        }));
  const cards: UsageCard[] = groups.map(({ key, label, base }) => {
    const n = ROW_COUNT[key] ?? (groupBy === "project" ? 2 : 1);
    // 份额按等差数列归一（sum(share) = 1），逐行值确定性可断言
    const rows: UsageRow[] = Array.from({ length: n }, (_, i) => {
      const share = (n - i) / ((n * (n + 1)) / 2);
      return {
        key: `${key}:${i}`,
        label: MODEL_POOL[i % MODEL_POOL.length],
        buckets: {
          inputFresh: Math.round(base.buckets.inputFresh * share),
          cacheRead: Math.round(base.buckets.cacheRead * share),
          cacheWrite: 0,
          output: Math.round(base.buckets.output * share),
        },
        metrics: {
          requestTotal: Math.round(base.metrics.requestTotal * share),
          cacheHitRate: base.metrics.cacheHitRate,
          userEst: base.metrics.userEst,
          requests: Math.max(1, Math.round(base.metrics.requests * share)),
        },
        sourceKind: base.sourceKind,
        // ⚠️ 记录页**卡内行**不带 `session_id` → `isSubagent` **两档都是 `null`**
        //（契约 §2 2026-10-03 裁决：算不出 = null；**不得**回退成 `false` 的「非子代理」语义）。
        // D17 的分层只在 dashboard 行与 `workSummary` 计数类上生效。
        isSubagent: null,
      };
    });
    return {
      toolId: key,
      toolLabel: label,
      buckets: base.buckets,
      metrics: base.metrics,
      rows,
    };
  });
  return {
    range,
    groupBy,
    // 目验「没量到 token」态（与 `zeroTokensOf` 同源，作用在卡片上）：卡片与**卡内行**的 token 数字
    // 清零、**计数类保留**（`requests` / `userEst` 不动——它们是量出来的真值）⇒ 记录页按**逐卡**判据
    // 把 token 位换成 `EM_DASH`（见 `range.ts::cardTokenUnmeasured`：窗口级判据在记录页不适用）。
    cards: mode === "unmeasured" ? cards.map(zeroCardTokens) : cards,
    availability: dash.availability,
    collectedAt: dash.collectedAt,
  };
}

/** CSV 文本夹具：形状与后端 `query.rs` 的 `CSV_HEADER` 约定一致，不含任何会话正文 */
export function mockUsageCsv(
  range: UsageRange,
  groupBy: UsageGroupBy,
  _filters: UsageFilters
): string {
  // ⚠️ 列名与列序**逐字对齐真实后端**（`src-tauri/src/services/usage/query.rs` 的 `CSV_HEADER`，
  // 11 列含 `userEst`，末列 `sourceKind`）：行尾换行、命中率 `{:.6}`、`userEst` 不可得 = **空单元格**、
  // 供应商不可得的 label = **空串**（后端把 i18n 键还原成空）。① 的 parity 测试把表头逐字钉死，
  // 错一处必红。`filters` 未参与构造：mock 不二次模拟筛选（与真机差异由联调目验覆盖）。
  const dash = mockUsageDashboard(range, groupBy);
  const head = [
    "groupKey",
    "label",
    "inputFresh",
    "cacheRead",
    "cacheWrite",
    "output",
    "requestTotal",
    "cacheHitRate",
    "requests",
    "userEst",
    "sourceKind",
  ].join(",");
  const lines = dash.rows.map((r) =>
    [
      csvEscape(r.key),
      csvEscape(r.label === UNKNOWN_PROVIDER_LABEL_KEY ? "" : r.label),
      r.buckets.inputFresh,
      r.buckets.cacheRead,
      r.buckets.cacheWrite,
      r.buckets.output,
      r.metrics.requestTotal,
      r.metrics.cacheHitRate.toFixed(6),
      r.metrics.requests,
      r.metrics.userEst === null ? "" : String(r.metrics.userEst),
      r.sourceKind,
    ].join(",")
  );
  return head + "\n" + lines.map((l) => l + "\n").join("");
}

/** RFC 4180 最小转义（与后端 `csv_escape` 同判据：含 `,` `"` `\n` `\r` 时加引号并把 `"` 翻倍） */
function csvEscape(s: string): string {
  return /[",\n\r]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
}

/** 设置项夹具（Rust `UsageSettings::default()` 同值：3 / 90 / 10 / today / random） */
const SETTINGS_DEFAULTS: UsageSettings = {
  enabled: true,
  miniBarRange: "today",
  miniBarToolRows: 3,
  detailRetentionDays: 90,
  collectIntervalMin: 10,
  providerMapRules: "",
  exportQuote: "",
  exportPose: "random",
};

/** 合并语义与后端 `merge_patch` 一致：patch 未提的字段保持原值，返回**完整 8 字段** */
export function mockUsageSettings(patch: UsageSettingsPatch = {}): UsageSettings {
  return { ...SETTINGS_DEFAULTS, ...patch };
}

// ── 用量看板 V2（Task 5）────────────────────────────────────────────────────
// 两端 mock（src/tauri-mock.ts 与 tests/msw/tauriMocks.ts）共用本段：形状与 Rust wire
// 逐字一致；状态可重置，测试之间互不污染。全部为人工合成夹具，绝不读写真实用量。

const cloneJson = <T>(value: T): T => JSON.parse(JSON.stringify(value)) as T;

const emptyV2Config = (): BillingConfig => ({
  revision: 0,
  profiles: [],
  rules: [],
  pricingRules: [],
});

let v2Config: BillingConfig = emptyV2Config();
let v2CommittedAt = 1_000_000;
/** revision → 已提交配置快照（mock undo 恢复历史内容；0 = 空配置不存） */
const v2History = new Map<number, BillingConfig>();

/**
 * 供应商别名的可变 mock 状态（Task 6）。
 * 初始给两条规则：一条 provider 别名、一条空 provider 的 toolModel 指派，
 * 供设置页 / 记录页浮窗目验列表、编辑与使用范围。
 */
const initialAliases = (): ProviderAliasRule[] => [
  {
    id: "alias-openrouter",
    kind: "provider",
    provider: "openrouter",
    sourceId: null,
    modelId: null,
    displayName: "OpenRouter",
  },
  {
    id: "alias-workbuddy-unknown",
    kind: "toolModel",
    provider: null,
    sourceId: "workbuddy",
    modelId: "",
    displayName: "WorkBuddy",
  },
];
let v2Aliases: ProviderAliasRule[] = initialAliases();

/** 手动覆盖价的可变 mock 状态（按归一化模型 ID 唯一）。 */
const initialOverrides = (): PriceOverrideView[] => [
  {
    normalizedModelId: "gpt-5",
    currency: "USD",
    input: "1.25",
    cacheRead: "0.125",
    cacheWrite: null,
    output: "10",
    timeRule: null,
    updatedAt: 1_700_000_000_000,
    sourceProvider: "openai",
    sourceModel: "gpt-5",
    releaseDate: "2025-08-07",
    snapshotDate: 1_700_000_000_000,
  },
];
let v2Overrides: PriceOverrideView[] = initialOverrides();

// ── 2026-10-20 计划 Task 5：观察条目 / 模型条目配置 / 精选目录（mock 状态）──────

/**
 * 观察条目的可变 mock 状态（A 段与 B 段的共同数据源）：
 * 覆盖非空 provider、历史 provider（当前无用量也在列）、空 provider 的「工具+模型」条目、
 * 多工具同显示名（合并面）四种形态。
 */
const initialObservedEntries = (): ObservedModelEntry[] => [
  {
    providerRaw: "openai",
    sourceId: null,
    modelId: "gpt-5",
    normalizedModelId: "gpt-5",
    displayProvider: "OpenAI",
    displayModelName: null,
    pricingProvider: null,
    pricingModel: null,
    totalTokens: 1234,
    recentTokens7d: 1234,
  },
  {
    // 历史 provider：当前范围无用量也在列（全历史语义）。
    providerRaw: "edenai",
    sourceId: null,
    modelId: "glm-5.3",
    normalizedModelId: "glm-5-3",
    displayProvider: "edenai",
    displayModelName: null,
    pricingProvider: null,
    pricingModel: null,
    totalTokens: 12,
    recentTokens7d: 12,
  },
  {
    // 多工具同显示名：openai + azure-openai 都映射到「OpenAI」。
    providerRaw: "azure-openai",
    sourceId: null,
    modelId: "gpt-5",
    normalizedModelId: "gpt-5",
    displayProvider: "OpenAI",
    displayModelName: null,
    pricingProvider: null,
    pricingModel: null,
    totalTokens: 567,
    recentTokens7d: 567,
  },
  {
    // 空 provider 条目：「工具+模型」单列。initialAliases 里已有同键 toolModel 规则
    //（alias-workbuddy-unknown → "WorkBuddy"），真机后端按别名解析后 displayProvider 回显
    // 「WorkBuddy」——夹具必须与别名状态一致，否则「清空 = 删别名」的入口在 mock 上不可达。
    providerRaw: null,
    sourceId: "workbuddy",
    modelId: "",
    normalizedModelId: "",
    displayProvider: "WorkBuddy",
    displayModelName: null,
    pricingProvider: null,
    pricingModel: null,
    totalTokens: 89,
    recentTokens7d: 89,
  },
];
let v2ObservedEntries: ObservedModelEntry[] = initialObservedEntries();

/** 观察条目读命令（全历史；与查询范围无关）。 */
export function mockObservedEntriesGet(): ObservedModelEntry[] {
  return cloneJson(v2ObservedEntries);
}

const identityMatches = (
  entry: ObservedModelEntry,
  request: ModelDisplayNameRequest | PricingIdentityRequest
): boolean =>
  entry.providerRaw === request.providerRaw &&
  (entry.sourceId ?? null) === (request.sourceId ?? null) &&
  entry.modelId === request.modelId;

/** 设置自定义模型显示名（null/空白 = 清除回 null）；返回刷新后的全量列表。 */
export function mockModelDisplayNameSet(
  request: ModelDisplayNameRequest
): Promise<ObservedModelEntry[]> {
  if (request.providerRaw === null && request.sourceId === null) {
    return Promise.reject({
      code: "usage-settings-invalid",
      detail: "model config identity is empty",
    });
  }
  const trimmed = request.displayName?.trim() ?? "";
  if (request.displayName !== null && trimmed === "") {
    return Promise.reject({
      code: "usage-settings-invalid",
      detail: "model config display name is empty after trim",
    });
  }
  const entry = v2ObservedEntries.find((item) => identityMatches(item, request));
  if (!entry) {
    return Promise.reject({
      code: "usage-settings-invalid",
      detail: "model config entry not observed",
    });
  }
  entry.displayModelName = trimmed === "" ? null : trimmed;
  return Promise.resolve(mockObservedEntriesGet());
}

/** 设置计价身份覆盖（null = 清除）；返回刷新后的全量列表。 */
export function mockPricingIdentitySet(
  request: PricingIdentityRequest
): Promise<ObservedModelEntry[]> {
  if (request.providerRaw === null && request.sourceId === null) {
    return Promise.reject({
      code: "usage-settings-invalid",
      detail: "model config identity is empty",
    });
  }
  const reference = request.reference;
  if (reference && (reference.providerId.trim() === "" || reference.modelId.trim() === "")) {
    return Promise.reject({
      code: "usage-settings-invalid",
      detail: "model config pricing reference is incomplete",
    });
  }
  const entry = v2ObservedEntries.find((item) => identityMatches(item, request));
  if (!entry) {
    return Promise.reject({
      code: "usage-settings-invalid",
      detail: "model config entry not observed",
    });
  }
  entry.pricingProvider = reference ? reference.providerId : null;
  entry.pricingModel = reference ? reference.modelId : null;
  return Promise.resolve(mockObservedEntriesGet());
}

/**
 * 目录搜索夹具（scope 过滤 + providerCount）：curated 只含官方/OpenRouter；
 * all 追加非精选条目；providerCount 基准 232（models.dev 2026-10-19 实测顶层
 * provider 数，「显示全部 N 个来源」的 N）。rates 仅供 quote/auto-match 复用。
 */
const MOCK_PRICING_PROVIDER_COUNT = 232;

interface MockCatalogEntry extends PricingCatalogEntry {
  rates: [string | null, string | null, string | null, string | null];
  /** 明确写出的人民币四价（没有则按 7.2 换算并标 cnyConverted）。 */
  cnyRates?: [string | null, string | null, string | null, string | null];
}

const CATALOG_SCOPE_FIXTURES: MockCatalogEntry[] = [
  {
    providerId: "openai",
    modelId: "gpt-5",
    releaseDate: "2025-08-07",
    hasRates: true,
    conditional: false,
    curatedKind: "official",
    rates: ["1.25", "0.125", null, "10"],
  },
  {
    providerId: "zhipuai",
    modelId: "glm-5.3",
    releaseDate: "2025-10-01",
    hasRates: true,
    conditional: false,
    curatedKind: "official",
    rates: ["1.2", "0.3", "0", "4.2"],
    cnyRates: ["8", "2", "0", "28"],
  },
  {
    providerId: "ollama-cloud",
    modelId: "deepseek-v4.1-flash",
    releaseDate: "2025-09-01",
    hasRates: true,
    conditional: false,
    curatedKind: null,
    rates: [null, null, null, null],
  },
  {
    providerId: "openrouter",
    modelId: "claude-sonnet-4-5",
    releaseDate: null,
    hasRates: true,
    conditional: true,
    curatedKind: "openrouter",
    rates: [null, "0.5", null, "5"],
  },
  {
    providerId: "aggregator-x",
    modelId: "gpt-5",
    releaseDate: "2026-01-01",
    hasRates: true,
    conditional: false,
    curatedKind: null,
    rates: ["0.01", null, null, "0.02"],
  },
];

export function mockPricingCatalogSearch(
  query?: string | null,
  limit?: number,
  scope?: "curated" | "all"
): PricingCatalogSearch {
  // scope 合法性由 mock invoke case 校验（非法值 reject usage-settings-invalid）。
  const resolvedScope = scope ?? "curated";
  const bounded = Math.min(Math.max(limit ?? 50, 1), 200);
  const needle = (query ?? "").trim().toLowerCase();
  const entries = CATALOG_SCOPE_FIXTURES.filter(
    (entry) =>
      (resolvedScope === "all" || entry.curatedKind !== null) &&
      (needle === "" ||
        entry.providerId.toLowerCase().includes(needle) ||
        entry.modelId.toLowerCase().includes(needle))
  )
    .slice(0, bounded)
    .map((entry) => {
      const { rates: _rates, ...rest } = entry;
      void _rates;
      return { ...rest };
    });
  return { entries, providerCount: MOCK_PRICING_PROVIDER_COUNT };
}

function quotePreviewOf(entry: MockCatalogEntry): PricingQuotePreview {
  const converted = (value: string | null) =>
    value === null ? null : String(Number(value) * FX_MOCK_RATE);
  const cnyRates: Array<string | null> = entry.cnyRates
    ? [...entry.cnyRates]
    : [...entry.rates].map(converted);
  return {
    reference: { providerId: entry.providerId, modelId: entry.modelId },
    input: entry.rates[0],
    cacheRead: entry.rates[1],
    cacheWrite: entry.rates[2],
    output: entry.rates[3],
    inputCny: cnyRates[0] ?? null,
    cacheReadCny: cnyRates[1] ?? null,
    cacheWriteCny: cnyRates[2] ?? null,
    outputCny: cnyRates[3] ?? null,
    cnyConverted: entry.cnyRates === undefined,
    releaseDate: entry.releaseDate,
    conditional: entry.conditional,
    snapshotDate: pricingFetchedAt,
    fxRate: "7.2",
    fxFetchedAt: pricingFetchedAt,
    fxFallback: false,
  };
}

export function mockPricingAutoMatch(modelId: string, _fallbackRate?: string): PricingAutoMatch {
  // 与真实后端 `auto_match_with_conn` 同语义：无 active 快照 = 目录为空（kind=none），
  // 不报错——与 `mockPricingQuoteGet` 的快照门控一致。
  if (pricingSnapshotId === null) {
    return { kind: "none", reference: null, quote: null };
  }
  const normalized = normalizeMockModelId(modelId);
  // exact：精选集合内「直营官方 > OpenRouter」——四价全 0/全空的条目不参与自动匹配
  //（与 Rust `MatchScope::Curated` 一致；非精选条目永不参与）。
  const hasNonzero = (entry: MockCatalogEntry): boolean =>
    entry.rates.some((rate) => rate !== null && Number(rate) !== 0);
  const curated = CATALOG_SCOPE_FIXTURES.filter(
    (entry) => entry.curatedKind !== null && hasNonzero(entry)
  );
  const exact =
    curated.find((entry) => entry.curatedKind === "official" && entry.modelId === normalized) ??
    curated.find((entry) => entry.curatedKind === "openrouter" && entry.modelId === normalized);
  if (exact) {
    return {
      kind: "exact",
      reference: { providerId: exact.providerId, modelId: exact.modelId },
      quote: quotePreviewOf(exact),
    };
  }
  // 前缀回退（噪声尾）同样在精选集合内、直营官方优先；未命中返回 none。
  const prefixHit =
    curated.find(
      (entry) => entry.curatedKind === "official" && normalized.startsWith(entry.modelId)
    ) ??
    curated.find(
      (entry) => entry.curatedKind === "openrouter" && normalized.startsWith(entry.modelId)
    );
  if (prefixHit && normalized !== prefixHit.modelId) {
    return {
      kind: "prefix",
      reference: { providerId: prefixHit.providerId, modelId: prefixHit.modelId },
      quote: quotePreviewOf(prefixHit),
    };
  }
  return { kind: "none", reference: null, quote: null };
}

/** 价格预览：精确键命中返回四价 + 快照日期；无条目 / 无快照 ⇒ null。 */
export function mockPricingQuoteGet(
  providerId: string,
  modelId: string,
  _fallbackRate?: string
): PricingQuotePreview | null {
  if (pricingSnapshotId === null) return null;
  const hit = CATALOG_SCOPE_FIXTURES.find(
    (entry) => entry.providerId === providerId && entry.modelId === modelId
  );
  return hit ? quotePreviewOf(hit) : null;
}

/** 测试 / 页面初始化时复位（revision 回到 0 空配置；别名与覆盖价回到初始夹具） */
export function resetUsageV2MockState(): void {
  v2Config = emptyV2Config();
  v2CommittedAt = 1_000_000;
  v2History.clear();
  v2Aliases = initialAliases();
  v2Overrides = initialOverrides();
  v2ObservedEntries = initialObservedEntries();
  pricingEnabled = false;
  pricingFetchedAt = null;
  pricingSnapshotId = null;
  pricingLastError = null;
  costTrendVariant = {};
}

/** 起始快照（revision=0 空配置）的拷贝 */
export function mockBillingConfig(): BillingConfig {
  return cloneJson(v2Config);
}

const v2Identity = (sourceId: UsageSourceId = "codex", modelId = "gpt-5") => ({
  sourceId,
  observedProvider: null,
  modelId,
});

const v2Buckets = (): UsageBuckets => ({
  inputFresh: 80,
  cacheRead: 20,
  cacheWrite: 0,
  output: 40,
});

const v2Metrics = (): UsageMetrics => ({
  requestTotal: 100,
  cacheHitRate: 0.2,
  userEst: 12,
  requests: 3,
});

const v2Usage = (
  kind: AttributionKind = "userAssigned",
  profileId: string | null = "profile-a"
): IdentityUsage => ({
  identity: v2Identity(),
  sourceKind: "measured",
  attribution: {
    billingProfileId: profileId,
    attributionKind: kind,
    ruleIds: kind === "userAssigned" ? ["rule-a"] : [],
    reason: kind === "ambiguous" ? "conflict" : kind === "unknown" ? "unassigned" : null,
  },
  buckets: v2Buckets(),
  metrics: v2Metrics(),
});

export function mockUsageIdentities(_range: UsageRange, filters: UsageFilters): IdentityUsage[] {
  if (filters.toolIds && !filters.toolIds.includes("codex")) return [];
  return [v2Usage()];
}

export function mockUsageTrend(range: UsageRange, selection: TrendSelection): UsageTrend {
  const day = range.preset !== "today";
  const point = (key: string, label: string, requestTotal: number, output: number) => ({
    key,
    label,
    buckets: { inputFresh: requestTotal, cacheRead: 0, cacheWrite: 0, output },
    metrics: { requestTotal, cacheHitRate: 0.2, userEst: 12, requests: 1 },
  });
  // 三点可画线；值合计 140 = hero（与前端的 hero/compare 口径一致）。
  const trend = day
    ? [
        point("2026-10-15", "10/15", 40, 0),
        point("2026-10-16", "10/16", 60, 10),
        point("2026-10-17", "10/17", 30, 0),
      ]
    : [
        point("2026-10-17T12", "12:00", 40, 0),
        point("2026-10-17T13", "13:00", 60, 10),
        point("2026-10-17T14", "14:00", 30, 0),
      ];
  return {
    selection,
    trend,
    hero: 140,
    compare: {
      prevBuckets: { inputFresh: 80, cacheRead: 0, cacheWrite: 0, output: 20 },
      prevMetrics: { requestTotal: 80, cacheHitRate: 0.1, userEst: 10, requests: 2 },
    },
    available: true,
    reason: null,
  };
}

// ── 2026-12-09 用量看板四维 Task 3：分组趋势 / 分组费用 / 分布共用的唯一数据集 ──
//
// 一份确定性合成数据，**同时派生**四维分布、四维趋势与四维费用：三张卡在同一窗口上
// 必然可对账（组 key 一致、Token 守恒），且覆盖验收要求：至少六个有效模型组、
// 同名模型异渠道（OpenAI / OpenRouter 都出现 gpt-5）、同渠道异工具（OpenAI 渠道同时
// 有 codex 与 claude 的 gpt-5）、未知模型（空串，模型维按工具拆行）、纯缺价模型。
//
// 数值策略：每个桶按 `index + 1` 放大，窗口合计 = 基础值 × Σ(index+1)，因此切窗口
// 时总量随之变化，而组结构不变。全部数字为整数，便于逐桶守恒断言。

interface GroupedCellDef {
  sourceId: UsageSourceId;
  projectKey: string;
  modelId: string;
  channelKey: string;
  channelKind: ChannelKind;
  displayProvider: string | null;
  billingProfileId: string | null;
  observedProvider: string | null;
  observedProviders: string[];
  hasEmptyProvider: boolean;
  attributionKind: AttributionKind;
  /** 每桶基础 Token（requestTotal + output 合计值；mock 不再拆四桶细分）。 */
  baseTokens: number;
  cacheHitRate: number | null;
  /** false = 该原始行无价（缺价 ≠ 0）。 */
  priced: boolean;
}

const GROUPED_CELLS: readonly GroupedCellDef[] = [
  // OpenAI 渠道：同渠道异工具（codex + claude 都产生 gpt-5）
  {
    sourceId: "codex",
    projectKey: "proj-a",
    modelId: "gpt-5",
    channelKey: "provider:OpenAI",
    channelKind: "alias",
    displayProvider: "OpenAI",
    billingProfileId: null,
    observedProvider: "openai",
    observedProviders: ["openai"],
    hasEmptyProvider: false,
    attributionKind: "observed",
    baseTokens: 100,
    cacheHitRate: 0.4,
    priced: true,
  },
  {
    sourceId: "claude",
    projectKey: "proj-a",
    modelId: "gpt-5",
    channelKey: "provider:OpenAI",
    channelKind: "alias",
    displayProvider: "OpenAI",
    billingProfileId: null,
    observedProvider: "openai",
    observedProviders: ["openai"],
    hasEmptyProvider: false,
    attributionKind: "observed",
    baseTokens: 60,
    cacheHitRate: 0.3,
    priced: true,
  },
  {
    sourceId: "codex",
    projectKey: "proj-a",
    modelId: "gpt-5-mini",
    channelKey: "provider:OpenAI",
    channelKind: "alias",
    displayProvider: "OpenAI",
    billingProfileId: null,
    observedProvider: "openai",
    observedProviders: ["openai"],
    hasEmptyProvider: false,
    attributionKind: "observed",
    baseTokens: 40,
    cacheHitRate: 0.2,
    priced: true,
  },
  // 同名模型异渠道：OpenRouter 的 gpt-5 与 OpenAI 的 gpt-5 是不同组
  {
    sourceId: "claude",
    projectKey: "proj-b",
    modelId: "gpt-5",
    channelKey: "provider:OpenRouter",
    channelKind: "alias",
    displayProvider: "OpenRouter",
    billingProfileId: null,
    observedProvider: "openrouter",
    observedProviders: ["openrouter"],
    hasEmptyProvider: false,
    attributionKind: "observed",
    baseTokens: 50,
    cacheHitRate: 0.5,
    priced: true,
  },
  // 显式计费绑定
  {
    sourceId: "claude",
    projectKey: "proj-b",
    modelId: "claude-sonnet-4-5",
    channelKey: "bp:profile-a",
    channelKind: "billingProfile",
    displayProvider: "Profile A",
    billingProfileId: "profile-a",
    observedProvider: null,
    observedProviders: [],
    hasEmptyProvider: true,
    attributionKind: "userAssigned",
    baseTokens: 45,
    cacheHitRate: 0.6,
    priced: true,
  },
  // 普通 provider（未配置别名）
  {
    sourceId: "codex",
    projectKey: "proj-a",
    modelId: "deepseek-v4.1-flash",
    channelKey: "provider:DeepSeek",
    channelKind: "provider",
    displayProvider: "DeepSeek",
    billingProfileId: null,
    observedProvider: "deepseek",
    observedProviders: ["deepseek"],
    hasEmptyProvider: false,
    attributionKind: "observed",
    baseTokens: 35,
    cacheHitRate: 0.45,
    priced: true,
  },
  {
    sourceId: "zcode",
    projectKey: "proj-c",
    modelId: "glm-5.3",
    channelKey: "provider:Zhipu",
    channelKind: "provider",
    displayProvider: "Zhipu",
    billingProfileId: null,
    observedProvider: "zhipu",
    observedProviders: ["zhipu"],
    hasEmptyProvider: false,
    attributionKind: "observed",
    baseTokens: 30,
    cacheHitRate: 0.25,
    priced: true,
  },
  // 未知模型（空串）：模型维按工具拆行（codex / claude 两条）
  {
    sourceId: "codex",
    projectKey: "proj-a",
    modelId: "",
    channelKey: "unassigned",
    channelKind: "unassigned",
    displayProvider: null,
    billingProfileId: null,
    observedProvider: null,
    observedProviders: [],
    hasEmptyProvider: true,
    attributionKind: "unknown",
    baseTokens: 20,
    cacheHitRate: null,
    priced: true,
  },
  {
    sourceId: "claude",
    projectKey: "proj-c",
    modelId: "",
    channelKey: "unassigned",
    channelKind: "unassigned",
    displayProvider: null,
    billingProfileId: null,
    observedProvider: null,
    observedProviders: [],
    hasEmptyProvider: true,
    attributionKind: "unknown",
    baseTokens: 15,
    cacheHitRate: null,
    priced: true,
  },
  // 纯缺价模型
  {
    sourceId: "codex",
    projectKey: "proj-a",
    modelId: "gpt-unpriced",
    channelKey: "provider:OpenAI",
    channelKind: "alias",
    displayProvider: "OpenAI",
    billingProfileId: null,
    observedProvider: "openai",
    observedProviders: ["openai"],
    hasEmptyProvider: false,
    attributionKind: "observed",
    baseTokens: 10,
    cacheHitRate: null,
    priced: false,
  },
  // 渠道可能混合（多原始 provider 冲突）
  {
    sourceId: "workbuddy",
    projectKey: "proj-d",
    modelId: "mixed-model",
    channelKey: "ambiguous",
    channelKind: "ambiguous",
    displayProvider: null,
    billingProfileId: null,
    observedProvider: null,
    observedProviders: ["acme", "beta"],
    hasEmptyProvider: false,
    attributionKind: "ambiguous",
    baseTokens: 25,
    cacheHitRate: 0.1,
    priced: true,
  },
];

/** 日档固定桶（7 天）；30 日与自定义在此基础上程序化扩展。 */
const GROUPED_DAY_KEYS: readonly string[] = [
  "2026-10-09",
  "2026-10-10",
  "2026-10-11",
  "2026-10-12",
  "2026-10-13",
  "2026-10-14",
  "2026-10-15",
];
/** 固定时钟：当前小时 = 12 ⇒ 近 5 个完整小时 07–11，今天 00–12（含当前小时）。 */
export const MOCK_USAGE_NOW_HOUR = 12;
const GROUPED_HOUR_KEYS: readonly string[] = Array.from(
  { length: 5 },
  (_, i) => `2026-10-15T${String(MOCK_USAGE_NOW_HOUR - 5 + i).padStart(2, "0")}`
);
/** 今日 00 到当前 12 共 13 桶（固定时钟）。 */
const GROUPED_TODAY_KEYS: readonly string[] = Array.from(
  { length: MOCK_USAGE_NOW_HOUR + 1 },
  (_, i) => `2026-10-15T${String(i).padStart(2, "0")}`
);

/**
 * 桶键 → 稳定样本权重：同一 bucket key 在任何范围 / 位置下取同一个值。
 * 小时键取 hour+1（00→1 … 12→13），日键取 day-of-month；跨午夜/重复账本键也稳定。
 */
function bucketWeight(bucketKey: string): number {
  const hour = /^\d{4}-\d{2}-\d{2}T(\d{2})$/.exec(bucketKey);
  if (hour) return Number(hour[1]) + 1;
  const day = /^\d{4}-\d{2}-(\d{2})$/.exec(bucketKey);
  if (day) return Number(day[1]);
  return 1;
}

function utcDayKey(ms: number): string {
  const d = new Date(ms);
  const y = d.getUTCFullYear();
  const m = String(d.getUTCMonth() + 1).padStart(2, "0");
  const day = String(d.getUTCDate()).padStart(2, "0");
  return `${y}-${m}-${day}`;
}

/**
 * 自定义区间校验：与 Rust `resolve_range` 同码同义（缺日期 / 无法解析 / 倒置）。
 * 在 fixture 内抛出 => async API 包装（`await invoke(...)`）自然转成 rejected promise。
 */
function assertValidCustomRange(range: UsageRange): void {
  if (range.preset !== "custom") return;
  const from = Date.parse(`${range.from ?? ""}T00:00:00Z`);
  const to = Date.parse(`${range.to ?? ""}T00:00:00Z`);
  if (!range.from || !Number.isFinite(from)) {
    throw { code: "usage-range-invalid", detail: "custom range: from missing" };
  }
  if (!range.to || !Number.isFinite(to)) {
    throw { code: "usage-range-invalid", detail: "custom range: to missing" };
  }
  if (to < from) {
    throw { code: "usage-range-invalid", detail: "custom range: from > to" };
  }
}

/**
 * 自定义区间跨度 >31 天：与 Rust `resolve_range` 同语义**保留结束端**（`to` 往前 31 天），
 * 不是从 `from` 往后截。
 */
function groupedBucketKeys(range: UsageRange): string[] {
  switch (range.preset) {
    case "last5h":
      return [...GROUPED_HOUR_KEYS];
    case "today":
      return [...GROUPED_TODAY_KEYS];
    case "last30d": {
      const end = Date.UTC(2026, 9, 15);
      return Array.from({ length: 30 }, (_, i) => utcDayKey(end - (29 - i) * 86_400_000));
    }
    case "custom": {
      const from = Date.parse(`${range.from ?? "2026-10-09"}T00:00:00Z`);
      const to = Date.parse(`${range.to ?? "2026-10-15"}T00:00:00Z`);
      const span = Math.floor((to - from) / 86_400_000) + 1;
      const days = Math.min(31, span);
      // 超上限时从结束端回溯（`to - (31 - 1)`），保留用户选中的结束日。
      const start = to - (days - 1) * 86_400_000;
      return Array.from({ length: days }, (_, i) => utcDayKey(start + i * 86_400_000));
    }
    default:
      return [...GROUPED_DAY_KEYS];
  }
}

function groupedGranularity(range: UsageRange): "hour" | "day" {
  return range.preset === "last5h" || range.preset === "today" ? "hour" : "day";
}

interface GroupedWindowRow extends GroupedCellDef {
  bucketKey: string;
  tokens: number;
}

/**
 * 窗口展开：每个桶的样本量由**桶键**稳定决定（`bucketWeight`），不随范围位置改变——
 * 同一 bucket key 在 today / last5h / 自定义窗口里取同一个值（review Major 2）。
 *
 * `zeroTokens=true` = 「没量到 token」形态（行仍在、计数照常，四桶合计 0）：只用于
 * 分组趋势/费用；分布保持旧夹具语义（pet 用例锁定 unmeasured 下分布仍有行）。
 */
function groupedWindowRows(
  range: UsageRange,
  zeroTokens = false
): {
  buckets: string[];
  rows: GroupedWindowRow[];
} {
  const buckets = groupedBucketKeys(range);
  const rows: GroupedWindowRow[] = [];
  for (const bucketKey of buckets) {
    const weight = bucketWeight(bucketKey);
    for (const cell of GROUPED_CELLS) {
      rows.push({
        ...cell,
        bucketKey,
        tokens: zeroTokens ? 0 : cell.baseTokens * weight,
      });
    }
  }
  return { buckets, rows };
}

interface GroupedAggregate {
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
  tokens: number;
  cacheHitRate: number | null;
  /** 该组是否含任何无价行。 */
  hasUnpriced: boolean;
}

/**
 * 四维分组：组 key 语义与 Rust `distribution_slot` 对齐（渠道维按解析渠道，
 * 模型维保留渠道上下文；未指定模型维按工具拆行，可能混合保留 provider 证据）。
 */
function groupedAggregates(
  rows: readonly GroupedWindowRow[],
  groupBy: DistributionGroup
): GroupedAggregate[] {
  const groups = new Map<string, GroupedAggregate & { hitTokens: number }>();
  for (const row of rows) {
    const sourceIds: UsageSourceId[] = [row.sourceId];
    let key: string;
    let label: string;
    let billingProfileId: string | null = null;
    let attributionKind: AttributionKind = row.attributionKind;
    let channelKey: string | null = null;
    let channelKind: ChannelKind | null = null;
    let displayProvider: string | null = null;
    let observedProvider: string | null = null;
    let observedProviders: string[] = [];
    let hasEmptyProvider = false;
    let modelId: string | null = null;
    if (groupBy === "tool") {
      key = `tool:${row.sourceId}`;
      label = row.sourceId;
      attributionKind = "unknown";
    } else if (groupBy === "project") {
      key = `project:${row.projectKey}`;
      // 真实后端：空项目键保留空串标签（不造 i18n 键；双语「未知」由前端按元数据渲染）。
      label = row.projectKey;
      attributionKind = "unknown";
    } else if (groupBy === "billingProfile") {
      key = `channel:${row.channelKey}`;
      label =
        row.channelKind === "unassigned"
          ? "usage.label.unassignedChannel"
          : row.channelKind === "ambiguous"
            ? "usage.label.ambiguousChannel"
            : (row.displayProvider ?? row.channelKey);
      billingProfileId = row.billingProfileId;
      channelKey = row.channelKey;
      channelKind = row.channelKind;
      displayProvider = row.displayProvider;
      observedProvider = row.observedProvider;
      observedProviders = [...row.observedProviders];
      hasEmptyProvider = row.hasEmptyProvider;
    } else {
      const channelContext =
        row.channelKind === "unassigned"
          ? `${row.channelKey}|${row.sourceId}|${row.modelId}`
          : row.channelKind === "ambiguous"
            ? `${row.channelKey}|${row.sourceId}|${row.observedProvider ?? row.observedProviders.join(",")}|${row.modelId}`
            : `${row.channelKey}|${row.modelId}`;
      key = `model:${channelContext}`;
      label = row.modelId;
      modelId = row.modelId;
      billingProfileId = row.billingProfileId;
      channelKey = row.channelKey;
      channelKind = row.channelKind;
      displayProvider = row.displayProvider;
      observedProvider = row.observedProvider;
      observedProviders = [...row.observedProviders];
      hasEmptyProvider = row.hasEmptyProvider;
    }
    const existing = groups.get(key);
    if (existing) {
      existing.tokens += row.tokens;
      existing.hasUnpriced ||= !row.priced;
      if (row.cacheHitRate !== null) {
        existing.hitTokens += row.tokens;
        existing.cacheHitRate =
          ((existing.cacheHitRate ?? 0) * (existing.hitTokens - row.tokens) +
            row.cacheHitRate * row.tokens) /
          existing.hitTokens;
      }
      for (const source of sourceIds) {
        if (!existing.sourceIds.includes(source)) existing.sourceIds.push(source);
      }
      existing.sourceIds.sort();
    } else {
      groups.set(key, {
        key,
        label,
        sourceIds,
        billingProfileId,
        attributionKind,
        channelKey,
        channelKind,
        displayProvider,
        observedProvider,
        observedProviders,
        hasEmptyProvider,
        modelId,
        tokens: row.tokens,
        cacheHitRate: row.cacheHitRate,
        hasUnpriced: !row.priced,
        hitTokens: row.cacheHitRate === null ? 0 : row.tokens,
      });
    }
  }
  return [...groups.values()]
    .map(({ hitTokens: _hitTokens, ...group }) => group)
    .sort((a, b) => b.tokens - a.tokens || a.key.localeCompare(b.key));
}

export function mockUsageDistribution(
  range: UsageRange,
  groupBy: DistributionGroup
): UsageDistribution {
  assertValidCustomRange(range);
  // 空态开关：与趋势/费用三卡一致（真实后端关闭总开关时分布同样返回零行）。
  if (mockUsageMode() === "empty") {
    return { groupBy, rows: [] };
  }
  // 「没量到 token」：保留分组与请求计数，但四桶全 0 ⇒ requestTotal / output 都是 0，
  // 分布卡按既有规则（零值不成行）自然显示空态；命中率同 Rust 零分母 ⇒ 0（不是 NaN）。
  const unmeasured = mockUsageMode() === "unmeasured";
  const { rows } = groupedWindowRows(range, unmeasured);
  const bucketsCount = groupedBucketKeys(range).length;
  const aggregates = groupedAggregates(rows, groupBy);
  const distributionRows: DistributionRow[] = aggregates.map((group) => ({
    key: group.key,
    label: group.label,
    sourceIds: [...group.sourceIds],
    billingProfileId: group.billingProfileId,
    attributionKind: group.attributionKind,
    buckets: { inputFresh: group.tokens, cacheRead: 0, cacheWrite: 0, output: 0 },
    metrics: {
      requestTotal: group.tokens,
      cacheHitRate: unmeasured ? 0 : (group.cacheHitRate ?? 0),
      userEst: null,
      requests: bucketsCount,
    },
    channelKey: group.channelKey,
    channelKind: group.channelKind,
    displayProvider: group.displayProvider,
    observedProvider: group.observedProvider,
    observedProviders: [...group.observedProviders],
    hasEmptyProvider: group.hasEmptyProvider,
    modelId: group.modelId,
  }));
  return { groupBy, rows: distributionRows };
}

// ── 分组趋势（Task 3）──────────────────────────────────────────────────────

export function mockUsageGroupedTrend(
  range: UsageRange,
  groupBy: DistributionGroup
): UsageGroupedTrend {
  assertValidCustomRange(range);
  // 空态开关（mam-mock-usage=empty）与真实后端「采集关闭 → 空形状，不造数据」同语义。
  if (mockUsageMode() === "empty") {
    return {
      groupBy,
      granularity: groupedGranularity(range),
      hasMeasuredTokens: false,
      buckets: [],
      series: [],
      totalTokens: 0,
      previousTotalTokens: null,
    };
  }
  const unmeasured = mockUsageMode() === "unmeasured";
  const { buckets, rows } = groupedWindowRows(range, unmeasured);
  // 每桶聚合（组 key 与同窗分布完全同源）。
  const perBucket = new Map<string, Map<string, number>>();
  for (const bucket of buckets) perBucket.set(bucket, new Map());
  for (const row of rows) {
    const agg = groupedAggregates([row], groupBy)[0];
    const bucketMap = perBucket.get(row.bucketKey)!;
    bucketMap.set(agg.key, (bucketMap.get(agg.key) ?? 0) + row.tokens);
  }
  const aggregates = groupedAggregates(rows, groupBy);
  const series: GroupedTrendSeries[] = aggregates.map((group) => ({
    key: group.key,
    label: group.label,
    sourceIds: [...group.sourceIds],
    billingProfileId: group.billingProfileId,
    attributionKind: group.attributionKind,
    channelKey: group.channelKey,
    channelKind: group.channelKind,
    displayProvider: group.displayProvider,
    observedProvider: group.observedProvider,
    observedProviders: [...group.observedProviders],
    hasEmptyProvider: group.hasEmptyProvider,
    modelId: group.modelId,
    totalTokens: group.tokens,
    values: buckets.map((bucket) => perBucket.get(bucket)!.get(group.key) ?? 0),
  }));
  const bucketRows: GroupedTrendBucket[] = buckets.map((bucket) => ({
    key: bucket,
    label:
      groupedGranularity(range) === "hour"
        ? `${bucket.slice(11)}:00`
        : `${Number(bucket.slice(5, 7))}/${Number(bucket.slice(8, 10))}`,
    totalTokens: [...perBucket.get(bucket)!.values()].reduce((sum, value) => sum + value, 0),
  }));
  const totalTokens = bucketRows.reduce((sum, bucket) => sum + bucket.totalTokens, 0);
  // 实测标记：只有确有非零计量（进入当前桶）才为 true；未测量 / 空窗一律 false。
  // 与 Rust `has_measured_tokens` 同义：净额相抵 0 仍可 true，但无观测必须是 false。
  const hasMeasuredTokens = rows.some((row) => row.tokens !== 0);
  return {
    groupBy,
    granularity: groupedGranularity(range),
    hasMeasuredTokens,
    buckets: bucketRows,
    series,
    totalTokens,
    // mock 固定给上一等长周期合计（非 null 便于 UI 比较路径可测）；空账本语义由
    // 空态开关（mam-mock-usage=empty）另行覆盖。
    previousTotalTokens: totalTokens > 0 ? Math.round(totalTokens * 0.8) : null,
  };
}

// ── 分组费用（Task 3）──────────────────────────────────────────────────────

/**
 * 双币计价单元（Task4 review）：费用表逐价行与费用时序图**共用同一份**，保证同窗同身份
 * 的金额、覆盖分子/分母与换算标记逐项一致。默认口径不变：USD $2/M、CNY ×7.2、
 * 零量/缺价行 unpriced 且金额 null（缺价 ≠ 0）。
 */
interface CellPrice {
  priced: boolean;
  usd: string | null;
  cny: string | null;
  usdConverted: boolean;
  cnyConverted: boolean;
  pricedTokens: number;
  unpricedTokens: number;
  coverageRate: number | null;
}

function priceGroupedCell(row: GroupedWindowRow): CellPrice {
  const priced = row.priced && row.tokens > 0;
  const usd = priced ? (row.tokens * 0.000002).toFixed(6) : null;
  const cny = usd === null ? null : (Number(usd) * 7.2).toFixed(6);
  return {
    priced,
    usd,
    cny,
    usdConverted: false,
    cnyConverted: usd !== null,
    pricedTokens: priced ? row.tokens : 0,
    unpricedTokens: priced ? 0 : row.tokens,
    coverageRate: priced ? 1 : null,
  };
}

function groupedCostRow(row: GroupedWindowRow, groupKey: string, bucketCount: number): CostRow {
  // 零量（「没量到 token」）行按 Rust 费用层语义如实未计价：priced_tokens=0、
  // status=unpriced、金额与覆盖率 null；零分母命中率是 null（不是 0/NaN）。
  const price = priceGroupedCell(row);
  const { priced, usd, cny } = price;
  // Rust `cache_hit_rate`：`request_total > 0` 才给比值，否则 null（本 mock 以 tokenUsage 代 requestTotal）。
  const cacheHitRate = row.tokens > 0 ? (row.cacheHitRate ?? null) : null;
  const key = `${groupKey}|cost:${row.sourceId}:${row.modelId || "unknown"}:${row.channelKey}:${priced ? "priced" : "unpriced"}`;
  return {
    key,
    identity: {
      sourceId: row.sourceId,
      observedProvider: row.observedProvider,
      modelId: row.modelId,
    },
    sourceIds: [row.sourceId],
    billingProfileId: row.billingProfileId,
    attributionKind: row.attributionKind,
    tokenUsage: row.tokens,
    cacheHitRate,
    estimatedUsd: price.usd,
    estimatedCny: price.cny,
    usdConverted: price.usdConverted,
    cnyConverted: price.cnyConverted,
    status: priced ? "priced" : "unpriced",
    pricedTokens: price.pricedTokens,
    unpricedTokens: price.unpricedTokens,
    coverageRate: price.coverageRate,
    statusCny: priced ? "priced" : "unpriced",
    pricedTokensCny: price.pricedTokens,
    unpricedTokensCny: price.unpricedTokens,
    coverageRateCny: price.coverageRate,
    pricingReference: priced
      ? { providerId: row.channelKey.replace(/^provider:/, ""), modelId: row.modelId }
      : null,
    pricingSnapshotId: priced ? "mock-pricing-snapshot:grouped" : null,
    pricingBasis: priced ? "baseCurrent" : "insufficient",
    priceUpdatedAt: priced ? 1_700_000_000_000 : null,
    reasons: priced ? [] : ["noPrice"],
    components: {
      input: priced
        ? {
            tokens: row.tokens,
            unitUsdPerMillion: "2",
            estimatedUsd: usd,
            unitCnyPerMillion: "14.4",
            estimatedCny: cny,
            usdConverted: false,
            cnyConverted: true,
          }
        : null,
      cacheRead: null,
      cacheWrite: null,
      output: null,
    },
    channelKey: row.channelKey,
    channelKind: row.channelKind,
    displayProvider: row.displayProvider,
    observedProviders: [...row.observedProviders],
    hasEmptyProvider: row.hasEmptyProvider,
    normalizedModelId: priced ? row.modelId || null : null,
    pricingReleaseDate: priced ? "2025-09-01" : null,
    priceOverride: false,
    priceRuleKind: "none",
    timeBreakdown: null,
    displayModelName: null,
  };
  void bucketCount;
}

export function mockUsageGroupedCosts(
  range: UsageRange,
  groupBy: DistributionGroup
): UsageGroupedCosts {
  assertValidCustomRange(range);
  // 空态开关：与真实后端「采集关闭 → 空组」同语义（金额/汇率面仍如实回传）。
  if (mockUsageMode() === "empty") {
    return {
      groupBy,
      groups: [],
      pricing: mockPricingStatus(),
      fxRate: "7.2",
      fxFetchedAt: pricingFetchedAt,
      fxSource: "er-api",
      fxFallback: false,
    };
  }
  const unmeasured = mockUsageMode() === "unmeasured";
  const { rows } = groupedWindowRows(range, unmeasured);
  const aggregates = groupedAggregates(rows, groupBy);
  const groups: UsageCostGroup[] = aggregates.map((group) => {
    // 明细按「父组 + 原身份（工具/模型/渠道/有价性）」隔离：同父组不同工具不会合并成
    // 一条代表行；条数不构成契约，测试不锁死。
    const detailCells = new Map<string, GroupedWindowRow[]>();
    for (const row of rows) {
      if (groupedAggregates([row], groupBy)[0].key !== group.key) continue;
      const detailKey = `${row.sourceId}|${row.modelId}|${row.channelKey}|${row.priced}`;
      detailCells.set(detailKey, [...(detailCells.get(detailKey) ?? []), row]);
    }
    const detailRows: CostRow[] = [...detailCells.values()].map((cellRows) => {
      const merged = cellRows.reduce<GroupedWindowRow>(
        (acc, item) => ({ ...acc, tokens: acc.tokens + item.tokens }),
        { ...cellRows[0], tokens: 0 }
      );
      return groupedCostRow(merged, group.key, cellRows.length);
    });
    const pricedTokens = detailRows.reduce((sum, row) => sum + row.pricedTokens, 0);
    const unpricedTokens = detailRows.reduce((sum, row) => sum + row.unpricedTokens, 0);
    const usdTotal = detailRows
      .filter((row) => row.estimatedUsd !== null)
      .reduce((sum, row) => sum + Number(row.estimatedUsd), 0);
    const cnyTotal = detailRows
      .filter((row) => row.estimatedCny !== null)
      .reduce((sum, row) => sum + Number(row.estimatedCny), 0);
    // 与 Rust `cost_status_of` 同义：有量且全覆盖 → priced；零已计价 → unpriced；否则 partial。
    // 零量父组（没量到 token）必须落在 unpriced，不得被「unpricedTokens=0」误判为 priced。
    const status =
      pricedTokens > 0 && unpricedTokens === 0
        ? "priced"
        : pricedTokens === 0
          ? "unpriced"
          : "partial";
    const coverageRate = group.tokens > 0 ? pricedTokens / group.tokens : null;
    // 零分母命中率：Rust 组级 `(request_total > 0).then(...)` ⇒ null（不是 0 / NaN）。
    const cacheHitRate = group.tokens > 0 ? (group.cacheHitRate ?? null) : null;
    return {
      key: group.key,
      label: group.label,
      sourceIds: [...group.sourceIds],
      billingProfileId: group.billingProfileId,
      attributionKind: group.attributionKind,
      channelKey: group.channelKey,
      channelKind: group.channelKind,
      displayProvider: group.displayProvider,
      observedProvider: group.observedProvider,
      observedProviders: [...group.observedProviders],
      hasEmptyProvider: group.hasEmptyProvider,
      modelId: group.modelId,
      tokenUsage: group.tokens,
      cacheHitRate,
      estimatedUsd: pricedTokens > 0 ? usdTotal.toFixed(6) : null,
      estimatedCny: pricedTokens > 0 ? cnyTotal.toFixed(6) : null,
      usdConverted: false,
      cnyConverted: pricedTokens > 0,
      status,
      statusCny: status,
      pricedTokens,
      unpricedTokens,
      coverageRate: coverageRate === null ? null : Math.min(1, coverageRate),
      pricedTokensCny: pricedTokens,
      unpricedTokensCny: unpricedTokens,
      coverageRateCny: coverageRate === null ? null : Math.min(1, coverageRate),
      displayModelName: null,
      rows: detailRows.sort((a, b) => b.tokenUsage - a.tokenUsage || a.key.localeCompare(b.key)),
    };
  });
  return {
    groupBy,
    groups: groups.sort((a, b) => b.tokenUsage - a.tokenUsage || a.key.localeCompare(b.key)),
    pricing: mockPricingStatus(),
    fxRate: "7.2",
    fxFetchedAt: pricingFetchedAt,
    fxSource: "er-api",
    fxFallback: false,
  };
}

// ── 费用时序投影（增量 Task 4）────────────────────────────────────────────
// 与真实后端同一份窗口行（groupedWindowRows）与组身份（groupedAggregates），
// 计价复用 `priceGroupedCell`（费用表逐价行的同一单元）：同窗同身份的 USD/CNY 金额、
// 覆盖分子/分母与换算标记逐项一致。金额以定点 BigInt 精确累加，输出 10^-15 串，
// 不经浮点；无已估分量时为 null（缺价 ≠ 0）。默认表数值不变（$2/M、CNY ×7.2）。

/**
 * 仅测试用的计价变体开关：让同一份费用图夹具也能演示**双币独立覆盖**与**费用额榜逆序**，
 * 不改动默认表 / 分享 / CSV 数值。`resetUsageV2MockState()` 复位。
 */
export interface CostTrendFixtureVariant {
  /** 该模型只有 CNY 原生价、无 USD 分量（CNY 覆盖独立高于 USD）。 */
  cnyOnlyModels?: string[];
  /** 该模型 USD 单价乘数（用于令费用额榜与 Token 榜逆序；默认 1）。 */
  usdMultiplier?: Record<string, number>;
}
let costTrendVariant: CostTrendFixtureVariant = {};
export function setCostTrendFixtureVariant(variant: CostTrendFixtureVariant): void {
  costTrendVariant = variant;
}

/** 表侧 6 位小数显示串 → 10^-15 定点 BigInt（精确，不改表数值）。 */
function fixedFromTable(raw: string | null): bigint {
  if (raw === null) return 0n;
  const [whole, fraction = ""] = raw.split(".");
  return (
    BigInt(whole) * 1_000_000_000_000_000n +
    (BigInt(fraction || "0") * 1_000_000_000_000_000n) / 1_000_000n
  );
}

/** 10^-15 定点 BigInt → 十进制串（无尾随零；0n → "0"）。 */
function fixed15String(scaled: bigint): string {
  const whole = scaled / 1_000_000_000_000_000n;
  const fraction = (scaled % 1_000_000_000_000_000n).toString().padStart(15, "0");
  const trimmed = fraction.replace(/0+$/, "");
  return trimmed ? `${whole}.${trimmed}` : whole.toString();
}

/**
 * 将若干计价单元（复用费用表的 priceGroupedCell）按币种累加成 CostTrendCurrency。
 * `converted` 只要有任一已计价分量由换算而来即为 true（与表组级 cnyConverted 同义）。
 */
function trendCurrencyOf(
  rows: readonly GroupedWindowRow[],
  kind: "usd" | "cny",
  /** 测试变体下的模型上下文（空 = 默认共享计价，不改表数值）。 */
  modelId = ""
): CostTrendCurrency {
  let total = 0;
  let priced = 0;
  let scaled = 0n;
  let converted = false;
  const cnyOnly = costTrendVariant.cnyOnlyModels?.includes(modelId) ?? false;
  for (const row of rows) {
    total += row.tokens;
    const price = priceGroupedCell(row);
    // 测试变体：CNY-only 模型无 USD 分量，CNY 按表单价原生计价（不换算）。
    if (cnyOnly && kind === "usd") continue;
    const amount = kind === "usd" ? price.usd : price.cny;
    if (amount === null) continue;
    if (price.pricedTokens === 0) continue;
    priced += price.pricedTokens;
    let cellScaled = fixedFromTable(amount);
    const multiplier = costTrendVariant.usdMultiplier?.[modelId];
    if (kind === "usd" && multiplier && multiplier !== 1) {
      cellScaled = (cellScaled * BigInt(Math.round(multiplier * 100))) / 100n;
    }
    scaled += cellScaled;
    if (kind === "usd" ? price.usdConverted : price.cnyConverted) converted = true;
  }
  const unpriced = total - priced;
  const status: CostStatus = priced === 0 ? "unpriced" : unpriced > 0 ? "partial" : "priced";
  return {
    amount: priced > 0 ? fixed15String(scaled) : null,
    pricedTokens: priced,
    unpricedTokens: unpriced,
    coverageRate: total > 0 ? priced / total : null,
    status,
    converted,
  };
}

function trendValueOf(rows: readonly GroupedWindowRow[], modelId = ""): CostTrendValue {
  return {
    hasSamples: rows.length > 0,
    tokenUsage: rows.reduce((sum, row) => sum + row.tokens, 0),
    usd: trendCurrencyOf(rows, "usd", modelId),
    cny: trendCurrencyOf(rows, "cny", modelId),
  };
}

/** 定点金额 → 可比较整数（按比例还原 10^-15 标度，用 BigInt 不丢精度）。 */
function trendAmountScaled(value: CostTrendValue): bigint {
  const text = value.usd.amount ?? "0";
  const [whole, fraction = ""] = text.split(".");
  const scaledFraction = BigInt(fraction.padEnd(15, "0").slice(0, 15) || "0");
  return BigInt(whole) * 1_000_000_000_000_000n + scaledFraction;
}

/**
 * 费用时序投影：四个视图共用同一窗口行与组身份（与 groupedTrend/groupedCosts 对齐），
 * 双币各自按独立覆盖与定点金额计价；`total` 视图无系列，仅桶/窗口全集。
 */
export function mockUsageCostTrend(range: UsageRange, view: CostTrendView): UsageCostTrend {
  assertValidCustomRange(range);
  // 非法 view 与 Rust serde 枚举拒绝同义（结构化错误，不静默当 total）。
  if (view !== "billingProfile" && view !== "model" && view !== "tool" && view !== "total") {
    throw { code: "usage-groupby-invalid", detail: `invalid cost trend view: ${String(view)}` };
  }
  const granularity = groupedGranularity(range);
  const common = {
    view,
    granularity,
    pricingGranularity: granularity,
    provenance: (granularity === "hour" ? "detail" : "daily") as "detail" | "daily",
    noUsableHours: false,
    unplaceableTokens: 0,
    dailyFallback: false,
    pricing: mockPricingStatus(),
    fxRate: "7.2",
    fxFetchedAt: pricingFetchedAt,
    fxSource: "er-api",
    fxFallback: false,
  };

  // 空态：保留窗口桶（零值、无样本），无系列（与后端「启用但无样本」同形）。
  if (mockUsageMode() === "empty") {
    const buckets: CostTrendBucket[] = groupedBucketKeys(range).map((key) => ({
      key,
      label:
        granularity === "hour"
          ? `${key.slice(11)}:00`
          : `${Number(key.slice(5, 7))}/${Number(key.slice(8, 10))}`,
      total: trendValueOf([]),
    }));
    return { ...common, state: "empty", buckets, series: [], total: trendValueOf([]) };
  }

  const unmeasured = mockUsageMode() === "unmeasured";
  const { buckets: bucketKeys, rows } = groupedWindowRows(range, unmeasured);
  const bucketLabel = (key: string): string =>
    granularity === "hour"
      ? `${key.slice(11)}:00`
      : `${Number(key.slice(5, 7))}/${Number(key.slice(8, 10))}`;
  const rowsOfBucket = (key: string): GroupedWindowRow[] =>
    rows.filter((row) => row.bucketKey === key);

  const buckets: CostTrendBucket[] = bucketKeys.map((key) => ({
    key,
    label: bucketLabel(key),
    total: trendValueOf(rowsOfBucket(key)),
  }));
  const total = trendValueOf(rows);

  const series: CostTrendSeries[] = [];
  if (view !== "total") {
    const groupBy = view;
    const aggregates = groupedAggregates(rows, groupBy);
    for (const group of aggregates) {
      const groupRows = rows.filter(
        (row) => groupedAggregates([row], groupBy)[0].key === group.key
      );
      series.push({
        key: group.key,
        label: group.label,
        sourceIds: [...group.sourceIds],
        billingProfileId: group.billingProfileId,
        attributionKind: group.attributionKind,
        channelKey: group.channelKey,
        channelKind: group.channelKind,
        displayProvider: group.displayProvider,
        observedProvider: group.observedProvider,
        observedProviders: [...group.observedProviders],
        hasEmptyProvider: group.hasEmptyProvider,
        modelId: group.modelId,
        // 测试变体（若设置）只作用于图的系列，不改费用表默认数值 / 分享 / CSV。
        total: trendValueOf(groupRows, group.modelId ?? ""),
        values: bucketKeys.map((key) =>
          trendValueOf(
            groupRows.filter((row) => row.bucketKey === key),
            group.modelId ?? ""
          )
        ),
      });
    }
    // 按 USD 定点金额降序、key 升序（与 Rust 同口径；费用榜可与 Token 榜逆序）。
    series.sort(
      (a, b) =>
        (trendAmountScaled(b.total) > trendAmountScaled(a.total)
          ? 1
          : trendAmountScaled(b.total) < trendAmountScaled(a.total)
            ? -1
            : 0) || a.key.localeCompare(b.key)
    );
  }

  return {
    ...common,
    state: total.hasSamples ? "hasSamples" : "empty",
    buckets,
    series,
    total,
  };
}

export function mockBillingGet(): BillingConfig {
  return cloneJson(v2Config);
}

export function mockBillingPreview(candidate: BillingConfig, _range: UsageRange): BillingPreview {
  const baseRevision = v2Config.revision;
  const next = cloneJson(candidate);
  next.revision = baseRevision + 1;
  return {
    baseRevision,
    candidate: next,
    matchedIdentities: [
      v2Usage("userAssigned", "profile-a"),
      v2Usage("ambiguous", null),
      {
        ...v2Usage("unknown", null),
        attribution: {
          billingProfileId: null,
          attributionKind: "unknown",
          ruleIds: [],
          reason: "bucketBoundary",
        },
      },
    ],
    matchedTokens: 140,
    ambiguousTokens: 40,
    boundaryTokens: 10,
  };
}

function conflict(): Promise<never> {
  return Promise.reject({
    code: "usage-settings-invalid",
    detail: "billing revision conflict",
  });
}

export function mockBillingCommit(request: BillingCommit): Promise<BillingRevision> {
  if (request.expectedRevision !== v2Config.revision) return conflict();
  const revision = v2Config.revision + 1;
  v2Config = { ...cloneJson(request.candidate), revision };
  v2History.set(revision, cloneJson(v2Config));
  v2CommittedAt += 1;
  return Promise.resolve({ revision, committedAt: v2CommittedAt });
}

export function mockBillingUndo(
  expectedRevision: number,
  targetRevision: number
): Promise<BillingRevision> {
  if (expectedRevision !== v2Config.revision) return conflict();
  let restored: BillingConfig;
  if (targetRevision < 0) {
    return Promise.reject({
      code: "usage-settings-invalid",
      detail: `billing revision not found: ${targetRevision}`,
    });
  } else if (targetRevision === 0) {
    restored = emptyV2Config();
  } else {
    const snapshot = v2History.get(targetRevision);
    if (!snapshot) {
      return Promise.reject({
        code: "usage-settings-invalid",
        detail: `billing revision not found: ${targetRevision}`,
      });
    }
    restored = cloneJson(snapshot);
  }
  const revision = v2Config.revision + 1;
  v2Config = { ...restored, revision };
  v2History.set(revision, cloneJson(v2Config));
  v2CommittedAt += 1;
  return Promise.resolve({ revision, committedAt: v2CommittedAt });
}

// ── Task 6：供应商别名 / 渠道选项 / 手动覆盖价 ───────────────────────────────

const aliasInvalid = (detail: string): Promise<never> =>
  Promise.reject({ code: "usage-settings-invalid", detail });

/** 与 Rust `channel::validate_rule` 同文案的 mock 侧校验；返回 null = 合法。 */
function aliasValidationError(rule: ProviderAliasRule): string | null {
  if (rule.id.trim() === "") return "provider alias id is empty";
  if (rule.displayName.trim() === "") {
    return `provider alias display name is empty: ${rule.id}`;
  }
  if (rule.kind === "provider") {
    if (rule.provider === null || rule.provider.trim() === "") {
      return `provider alias provider is empty: ${rule.id}`;
    }
    if (rule.sourceId !== null || rule.modelId !== null) {
      return `provider alias source/model key is invalid: ${rule.id}`;
    }
  } else {
    if (rule.provider !== null || rule.sourceId === null || rule.modelId === null) {
      return `provider alias source/model key is invalid: ${rule.id}`;
    }
  }
  return null;
}

/** 目标键冲突（忽略同 id 的覆盖式更新）；返回冲突键或 null。 */
function aliasKeyConflict(rule: ProviderAliasRule): string | null {
  const conflict = v2Aliases.find((item) => {
    if (item.id === rule.id || item.kind !== rule.kind) return false;
    return rule.kind === "provider"
      ? item.provider === rule.provider
      : item.sourceId === rule.sourceId && item.modelId === rule.modelId;
  });
  if (!conflict) return null;
  return rule.kind === "provider"
    ? `provider:${rule.provider}`
    : `toolModel:${rule.sourceId}:${rule.modelId}`;
}

export function mockProviderAliasesGet(): ProviderAliasConfig {
  return { aliases: cloneJson(v2Aliases) };
}

export function mockProviderAliasUpsert(rule: ProviderAliasRule): Promise<ProviderAliasConfig> {
  const validation = aliasValidationError(rule);
  if (validation) return aliasInvalid(validation);
  const conflict = aliasKeyConflict(rule);
  if (conflict) return aliasInvalid(`provider alias key already exists: ${conflict}`);
  const index = v2Aliases.findIndex((item) => item.id === rule.id);
  if (index >= 0) {
    v2Aliases[index] = cloneJson(rule);
  } else {
    v2Aliases.push(cloneJson(rule));
  }
  return Promise.resolve(mockProviderAliasesGet());
}

export function mockProviderAliasDelete(id: string): Promise<ProviderAliasConfig> {
  v2Aliases = v2Aliases.filter((rule) => rule.id !== id);
  return Promise.resolve(mockProviderAliasesGet());
}

/** 趋势渠道选项：只含可筛选类型；range 只影响 Token 量级（键不随 range 变化）。 */
export function mockChannelOptions(range: UsageRange): ChannelOption[] {
  const days = range.preset === "last30d" ? 30 : range.preset === "last7d" ? 7 : 1;
  const option = (
    key: string,
    label: string,
    kind: ChannelKind,
    billingProfileId: string | null,
    tokenUsage: number
  ): ChannelOption => ({ key, label, kind, billingProfileId, tokenUsage });
  return [
    option("bp:profile-a", "Profile A", "billingProfile", "profile-a", 900 * days),
    option("provider:OpenRouter", "OpenRouter", "alias", null, 500 * days),
    option("provider:anthropic", "anthropic", "provider", null, 300 * days),
  ];
}

/** 与 Rust `normalize_model_id` 的常用路径对齐（trim / 小写 / 取最后一段 / 折叠分隔符）。 */
function normalizeMockModelId(raw: string): string {
  const lowered = raw.trim().toLowerCase();
  if (lowered === "") return "";
  const tail = lowered.slice(lowered.lastIndexOf("/") + 1);
  return tail.replace(/[._]/g, "-").replace(/-{2,}/g, "-").replace(/^-|-$/g, "");
}

const MOCK_RATE = /^\d+(?:\.\d{1,9})?$/;

function validMockRate(value: string | null): boolean {
  return value === null || MOCK_RATE.test(value);
}

function overrideSource(
  normalizedModelId: string
): Pick<PriceOverrideView, "sourceProvider" | "sourceModel" | "releaseDate" | "snapshotDate"> {
  if (normalizedModelId === "gpt-5") {
    return {
      sourceProvider: "openai",
      sourceModel: "gpt-5",
      releaseDate: "2025-08-07",
      snapshotDate: 1_700_000_000_000,
    };
  }
  return {
    sourceProvider: null,
    sourceModel: null,
    releaseDate: null,
    snapshotDate: null,
  };
}

export function mockPricingOverridesGet(): PriceOverrideView[] {
  return cloneJson(v2Overrides);
}

export function mockPricingOverrideSet(
  request: PriceOverrideRequest
): Promise<PriceOverrideView[]> {
  const normalizedModelId = normalizeMockModelId(request.normalizedModelId);
  if (normalizedModelId === "") {
    return aliasInvalid("price override normalizedModelId is empty");
  }
  const components = [
    ["input", request.input],
    ["cacheRead", request.cacheRead],
    ["cacheWrite", request.cacheWrite],
    ["output", request.output],
  ] as const;
  for (const [component, value] of components) {
    if (!validMockRate(value)) {
      return aliasInvalid(`price override rate is invalid: ${component}`);
    }
  }
  if (components.every(([, value]) => value === null)) {
    return aliasInvalid("price override must set at least one rate");
  }
  // 分时规则（2026-10-21）：与 Rust `request_time_rule` 同口径做最小校验，
  // 并把规则原样挂到视图上，供「保存 → 重取 → 编辑回填」闭环。
  const timeRule = request.timeRule ?? null;
  if (timeRule) {
    const hourValid = (value: string): boolean => /^(?:[01]\d|2[0-3]):00$/.test(value);
    if (!["local", "asiaShanghai", "utc"].includes(timeRule.timezone)) {
      return aliasInvalid("time price rule timezone is invalid");
    }
    if (timeRule.windows.length === 0) {
      return aliasInvalid("time price rule requires at least one window");
    }
    for (const window of timeRule.windows) {
      if (!hourValid(window.start) || !hourValid(window.end)) {
        return aliasInvalid("time price window must use whole hours");
      }
      if (window.start === window.end) {
        return aliasInvalid("time price window start and end must differ");
      }
    }
    const toMinutes = (value: string): number => {
      const [hour, minute] = value.split(":").map(Number);
      return hour * 60 + minute;
    };
    const segments = timeRule.windows.flatMap((window): Array<[number, number]> => {
      const start = toMinutes(window.start);
      const end = toMinutes(window.end);
      return start < end
        ? [[start, end]]
        : [
            [start, 1440],
            [0, end],
          ];
    });
    for (let index = 0; index < segments.length; index += 1) {
      for (let next = index + 1; next < segments.length; next += 1) {
        if (segments[index][0] < segments[next][1] && segments[next][0] < segments[index][1]) {
          return aliasInvalid("time price windows must not overlap");
        }
      }
    }
    const offpeak = [
      timeRule.offpeakInput,
      timeRule.offpeakCacheRead,
      timeRule.offpeakCacheWrite,
      timeRule.offpeakOutput,
    ];
    for (const value of offpeak) {
      if (!validMockRate(value)) {
        return aliasInvalid("time price offpeak rate is invalid");
      }
    }
    if (offpeak.every((value) => value === null)) {
      return aliasInvalid("time price rule must set at least one offpeak rate");
    }
  }
  const view: PriceOverrideView = {
    normalizedModelId,
    currency: request.currency ?? "USD",
    input: request.input,
    cacheRead: request.cacheRead,
    cacheWrite: request.cacheWrite,
    output: request.output,
    timeRule,
    updatedAt: Date.now(),
    ...overrideSource(normalizedModelId),
  };
  const index = v2Overrides.findIndex((item) => item.normalizedModelId === normalizedModelId);
  if (index >= 0) {
    v2Overrides[index] = view;
  } else {
    v2Overrides.push(view);
  }
  v2Overrides.sort((a, b) => a.normalizedModelId.localeCompare(b.normalizedModelId));
  return Promise.resolve(mockPricingOverridesGet());
}

export function mockPricingOverrideDelete(normalizedModelId: string): Promise<PriceOverrideView[]> {
  const normalized = normalizeMockModelId(normalizedModelId);
  if (normalized !== "") {
    v2Overrides = v2Overrides.filter((item) => item.normalizedModelId !== normalized);
  }
  return Promise.resolve(mockPricingOverridesGet());
}

// ── Task 11：定价状态与费用行 ───────────────────────────────────────────────

let pricingEnabled = false;
let pricingFetchedAt: number | null = null;
let pricingSnapshotId: string | null = null;
let pricingLastError: string | null = null;

/** 与 Rust `PRICING_TTL_MS` 同口径：24 小时 */
const PRICING_TTL_MS = 24 * 60 * 60 * 1000;

export function mockPricingStatus(): PricingStatus {
  return {
    enabled: pricingEnabled,
    snapshotId: pricingSnapshotId,
    fetchedAt: pricingFetchedAt,
    // 与真实 `pricing_status_conn` 同义：active 缺失 / fetchedAt 缺失 / 过期 / 有错误。
    // **不包含 enabled**：停用不会把已有快照变成 stale。
    stale:
      pricingSnapshotId === null ||
      pricingFetchedAt === null ||
      Date.now() - pricingFetchedAt >= PRICING_TTL_MS ||
      pricingLastError !== null,
    refreshing: false,
    lastError: pricingLastError,
    fxRate: "7.2",
    fxFetchedAt: pricingFetchedAt,
    fxSource: "er-api",
    fxFallback: false,
  };
}

export function mockPricingGet(): PricingStatus {
  return mockPricingStatus();
}

export function mockPricingSetEnabled(enabled: boolean): PricingStatus {
  // 只切开关；快照留给 mockPricingRefresh 填充（与真实后端「开启只触发后台刷新」一致）。
  pricingEnabled = enabled;
  if (enabled) pricingLastError = null;
  return mockPricingStatus();
}

export function mockPricingRefresh(): PricingStatus {
  if (pricingEnabled) {
    pricingFetchedAt = Date.now();
    pricingSnapshotId = `mock-pricing-snapshot:${pricingFetchedAt}`;
    pricingLastError = null;
  }
  return mockPricingStatus();
}

/**
 * 定价目录搜索夹具（手工测试回归）：覆盖「有价 / 缺价 / 条件价」三种条目形态。
 * 与真实后端同语义：无 active 快照返回空数组；大小写不敏感子串；
 * limit clamp 到 1..=200（缺省 50）；按 provider/model 字典序。
 */
const PRICING_CATALOG_FIXTURES: PricingCatalogEntry[] = [
  {
    providerId: "ollama-cloud",
    modelId: "deepseek-v4.1-flash",
    releaseDate: "2025-09-01",
    hasRates: true,
    conditional: false,
    curatedKind: null,
  },
  {
    providerId: "ollama-cloud",
    modelId: "kimi-k2",
    releaseDate: null,
    hasRates: false,
    conditional: false,
    curatedKind: null,
  },
  {
    providerId: "zhipuai-coding-plan",
    modelId: "glm-5.3",
    releaseDate: "2025-10-01",
    hasRates: true,
    conditional: true,
    curatedKind: null,
  },
];

export function mockPricingCatalog(query?: string | null, limit?: number): PricingCatalogEntry[] {
  // 与真实后端一致：无 active 快照时搜索必然为空（前端用 usage_pricing_get 区分提示）。
  if (pricingSnapshotId === null) return [];
  const bounded = Math.min(Math.max(limit ?? 50, 1), 200);
  const needle = (query ?? "").trim().toLowerCase();
  return PRICING_CATALOG_FIXTURES.filter(
    (entry) =>
      needle === "" ||
      entry.providerId.toLowerCase().includes(needle) ||
      entry.modelId.toLowerCase().includes(needle)
  )
    .slice(0, bounded)
    .map((entry) => ({ ...entry }));
}

const FX_MOCK_RATE = 7.2;

const v2CostComponent = (
  tokens: number,
  unit: string,
  amount: string,
  cnyUnit?: string,
  cnyAmount?: string,
  cnyConverted = true
): CostComponent => ({
  tokens,
  unitUsdPerMillion: unit,
  estimatedUsd: amount,
  unitCnyPerMillion: cnyUnit ?? String(Number(unit) * FX_MOCK_RATE),
  estimatedCny: cnyAmount ?? String(Number(amount) * FX_MOCK_RATE),
  usdConverted: false,
  cnyConverted,
});

/** 合成费用行：覆盖 priced / partial / unpriced、同模型不同渠道、null 覆盖率与 null 金额。 */
export function mockUsageCosts(range: UsageRange): UsageCosts {
  const identity = (sourceId: "codex" | "claude", modelId = "gpt-5"): IdentityKey => ({
    sourceId,
    observedProvider: null,
    modelId,
  });
  // 覆盖价来自可变 mock 状态：删除后费用行同步回到目录基准价（Task 8 UI 需可见该联动）。
  const gpt5Override = v2Overrides.find((view) => view.normalizedModelId === "gpt-5");
  const priced: CostRow = {
    key: "model:bp:profile-a:gpt-5",
    identity: identity("codex"),
    sourceIds: ["codex"],
    billingProfileId: "profile-a",
    attributionKind: "userAssigned",
    tokenUsage: 160,
    cacheHitRate: 0.2,
    estimatedUsd: "0.000529",
    estimatedCny: "0.0038088",
    usdConverted: false,
    cnyConverted: true,
    status: "priced",
    pricedTokens: 160,
    unpricedTokens: 0,
    coverageRate: 1,
    statusCny: "priced",
    pricedTokensCny: 160,
    unpricedTokensCny: 0,
    coverageRateCny: 1,
    pricingReference: { providerId: "openai", modelId: "gpt-5" },
    pricingSnapshotId: "mock-pricing-snapshot:1",
    pricingBasis: gpt5Override ? "userOverride" : "baseCurrent",
    priceUpdatedAt: 1_000,
    reasons: [],
    components: {
      input: v2CostComponent(100, "2", "0.0002"),
      cacheRead: v2CostComponent(20, "0.2", "0.000004"),
      cacheWrite: v2CostComponent(10, "2.5", "0.000025"),
      output: v2CostComponent(30, "10", "0.0003"),
    },
    channelKey: "bp:profile-a",
    channelKind: "billingProfile",
    displayProvider: "Profile A",
    observedProviders: [],
    hasEmptyProvider: false,
    normalizedModelId: "gpt-5",
    pricingReleaseDate: "2025-08-07",
    priceOverride: Boolean(gpt5Override),
    priceRuleKind: gpt5Override?.timeRule ? "time" : gpt5Override ? "fixed" : "none",
    timeBreakdown: null,
    displayModelName: null,
  };
  const partial: CostRow = {
    key: "model:provider:OpenRouter:claude-sonnet-4-5",
    identity: {
      sourceId: "claude",
      observedProvider: "openrouter",
      modelId: "claude-sonnet-4-5",
    },
    sourceIds: ["claude"],
    billingProfileId: null,
    attributionKind: "observed",
    tokenUsage: 100,
    cacheHitRate: null,
    estimatedUsd: "0.0002",
    estimatedCny: "0.00144",
    usdConverted: false,
    cnyConverted: true,
    status: "partial",
    pricedTokens: 50,
    unpricedTokens: 50,
    coverageRate: 0.5,
    statusCny: "partial",
    pricedTokensCny: 50,
    unpricedTokensCny: 50,
    coverageRateCny: 0.5,
    pricingReference: { providerId: "anthropic", modelId: "claude-sonnet-4-5" },
    pricingSnapshotId: "mock-pricing-snapshot:1",
    pricingBasis: "baseCurrent",
    priceUpdatedAt: 1_000,
    reasons: ["unpricedComponent"],
    components: {
      input: null,
      cacheRead: v2CostComponent(20, "0.2", "0.000004"),
      cacheWrite: null,
      output: v2CostComponent(30, "10", "0.0003"),
    },
    channelKey: "provider:OpenRouter",
    channelKind: "alias",
    displayProvider: "OpenRouter",
    observedProviders: ["openrouter"],
    hasEmptyProvider: false,
    normalizedModelId: "claude-sonnet-4-5",
    pricingReleaseDate: "2025-08-07",
    priceOverride: false,
    priceRuleKind: "none",
    timeBreakdown: null,
    displayModelName: null,
  };
  const unpriced: CostRow = {
    key: "unknown:unassigned:gpt-unpriced",
    identity: identity("codex", "gpt-unpriced"),
    sourceIds: ["codex"],
    billingProfileId: null,
    attributionKind: "unknown",
    tokenUsage: 0,
    cacheHitRate: null,
    estimatedUsd: null,
    estimatedCny: null,
    usdConverted: false,
    cnyConverted: false,
    status: "unpriced",
    pricedTokens: 0,
    unpricedTokens: 0,
    coverageRate: null,
    statusCny: "unpriced",
    pricedTokensCny: 0,
    unpricedTokensCny: 0,
    coverageRateCny: null,
    pricingReference: null,
    pricingSnapshotId: null,
    pricingBasis: "insufficient",
    priceUpdatedAt: null,
    reasons: ["noPrice"],
    components: { input: null, cacheRead: null, cacheWrite: null, output: null },
    channelKey: "unassigned",
    channelKind: "unassigned",
    displayProvider: null,
    observedProviders: [],
    hasEmptyProvider: false,
    normalizedModelId: null,
    pricingReleaseDate: null,
    priceOverride: false,
    priceRuleKind: "none",
    timeBreakdown: null,
    displayModelName: null,
  };
  // dsh 明细全价行变体（2026-10-20 计划 Task 4/7）：明细按日聚合路径下 dsh 四桶
  // 全量计价（baseCurrent、无 untrusted reason），D 卡新表格的「四行三列」小表展示用。
  const dshFull: CostRow = {
    key: "model:provider:zhipu:dsh-glm",
    identity: {
      sourceId: "dsh",
      observedProvider: "zhipu",
      modelId: "dsh-glm",
    },
    sourceIds: ["dsh"],
    billingProfileId: null,
    attributionKind: "observed",
    tokenUsage: 200,
    cacheHitRate: 0.25,
    estimatedUsd: "0.0012",
    // 原生人民币价（虚线下划线不出现）
    estimatedCny: "0.0086",
    usdConverted: false,
    cnyConverted: false,
    status: "priced",
    pricedTokens: 200,
    unpricedTokens: 0,
    coverageRate: 1,
    statusCny: "priced",
    pricedTokensCny: 200,
    unpricedTokensCny: 0,
    coverageRateCny: 1,
    pricingReference: { providerId: "zhipuai", modelId: "glm-5.3" },
    pricingSnapshotId: "mock-pricing-snapshot:1",
    pricingBasis: "baseCurrent",
    priceUpdatedAt: 1_000,
    reasons: [],
    components: {
      input: v2CostComponent(120, "1.1", "0.000132", "0.79", "0.00095", false),
      cacheRead: v2CostComponent(40, "0.11", "0.0000044", "0.079", "0.0000317", false),
      cacheWrite: v2CostComponent(10, "2.2", "0.000022", "1.58", "0.000158", false),
      output: v2CostComponent(30, "3.3", "0.000099", "2.37", "0.000713", false),
    },
    channelKey: "provider:zhipu",
    channelKind: "alias",
    displayProvider: "智谱直连",
    observedProviders: ["zhipu"],
    hasEmptyProvider: false,
    normalizedModelId: "dsh-glm",
    pricingReleaseDate: "2025-10-01",
    priceOverride: false,
    priceRuleKind: "none",
    timeBreakdown: null,
    displayModelName: null,
  };
  return {
    range,
    rows: [cloneJson(priced), cloneJson(partial), cloneJson(dshFull), cloneJson(unpriced)],
    pricing: mockPricingStatus(),
    fxRate: "7.2",
    fxFetchedAt: pricingFetchedAt,
    fxSource: "er-api",
    fxFallback: false,
  };
}

const COST_CSV_HEADER =
  "billing_profile_id,billing_profile_name,source_ids,observed_provider,model_id,attribution_kind,token_usage,estimated_usd,status,priced_tokens,unpriced_tokens,coverage_rate,pricing_provider,pricing_model,pricing_snapshot_id,pricing_basis,price_updated_at,channel_key,channel_kind,display_provider,normalized_model_id,pricing_release_date,price_override,price_rule_kind,display_model_name";

function csvCell(value: string): string {
  const neutralized = /^[=+\-@\t\r\n]/.test(value) ? `'${value}` : value;
  return `"${neutralized.replace(/"/g, '""')}"`;
}

export function mockUsageCostCsv(range: UsageRange): string {
  const costs = mockUsageCosts(range);
  const lines = costs.rows.map((row) => {
    const cells = [
      row.billingProfileId ?? "",
      row.billingProfileId === "profile-a"
        ? "Profile A"
        : row.billingProfileId === "profile-b"
          ? "Profile B"
          : "",
      row.sourceIds.join(","),
      // 与 Rust 侧同口径：仅在证据唯一且无空 provider 行时填写单值列。
      row.hasEmptyProvider || row.observedProviders.length !== 1 ? "" : row.observedProviders[0],
      row.identity.modelId,
      row.attributionKind,
      String(row.tokenUsage),
      row.estimatedUsd ?? "",
      row.status,
      String(row.pricedTokens),
      String(row.unpricedTokens),
      row.coverageRate === null ? "" : row.coverageRate.toFixed(6),
      row.pricingReference?.providerId ?? "",
      row.pricingReference?.modelId ?? "",
      row.pricingSnapshotId ?? "",
      row.pricingBasis,
      row.priceUpdatedAt === null ? "" : String(row.priceUpdatedAt),
      row.channelKey,
      row.channelKind,
      row.displayProvider ?? "",
      row.normalizedModelId ?? "",
      row.pricingReleaseDate ?? "",
      row.priceOverride ? "true" : "false",
      row.priceRuleKind,
      row.displayModelName ?? "",
    ];
    return cells.map(csvCell).join(",");
  });
  return [COST_CSV_HEADER, ...lines].join("\n") + "\n";
}

// ── TPS 短时抽样（2026-10-24 计划 Task 8）────────────────────────────────
// 形状与 src/types/tps.ts / Rust 侧 commands/tps.rs 对齐；**停用态判定只认
// snapshot.disabled**（refresh 的 reason 可能是 rate-limited，不用于停用渲染）。

/** mock 系列：zcode + glm + stream-observed（channel 无 = null）。 */
export function mockTpsSeriesKey(): TpsSeriesKey {
  return {
    tool: "zcode",
    model: "glm-5.3-flash",
    channel: null,
    method: "stream-observed",
    referenceProfileId: null,
  };
}

/** 七来源的真实状态样例（detail 带机器可读 `tps-status=` 前缀；codex 缺口单列）。 */
export function mockTpsSourceStates(): TpsSourceState[] {
  const st = (source: string, detail: string): TpsSourceState => ({
    source,
    cursor: { source, value: "mock-cursor" },
    ok: true,
    detail,
  });
  return [
    st("zcode", "tps-status=active"),
    st("dsh", "tps-status=active"),
    st("kimi", "tps-status=active; sdk-retry-not-visible"),
    st("workbuddy", "tps-status=active"),
    st("claude", "tps-status=unconfigured; tps-installed=false"),
    st("opencode", "tps-status=unconfigured; tps-installed=false"),
    st(
      "codex",
      "tps-status=insufficient-timing; insufficient-generation-timing: no reliable per-call generation window"
    ),
  ];
}

let tpsPreviews: TpsInstallPreview[] = [];

/** 快照样例：单 series，lastCall 40 秒前（新鲜），当前回合有已采样完成部分。 */
export function mockTpsSnapshotResult(_selection?: TpsSelection | null): TpsSnapshotResult {
  const now = Date.now();
  const base = {
    modelMs: 45_200,
    toolMs: 8_100,
    avgFirstTokenMs: 1_230,
    tps: 86.4,
    sampleCount: 12,
    ttftSampleCount: 9,
    candidateCount: 15,
    timedModelCount: 14,
    timedToolCount: 6,
    failedCount: 2,
    cancelledCount: 1,
    missingTimingCount: 0,
    method: "stream-observed" as const,
    outputScope: "providerReported" as const,
    quality: "normal" as const,
  };
  return {
    disabled: false,
    snapshot: {
      series: [
        {
          seriesKey: mockTpsSeriesKey(),
          lastCall: {
            ...base,
            latestEndedAt: now - 40_000,
            ageMs: 40_000,
          },
          currentTurn: {
            ...base,
            tps: 72.5,
            sampleCount: 4,
            ttftSampleCount: 3,
            latestEndedAt: now - 12_000,
            ageMs: 12_000,
          },
          latestEndedAt: now - 40_000,
          ageMs: 40_000,
          nullReason: null,
        },
      ],
      sourceStates: mockTpsSourceStates(),
    },
  };
}

/** 曲线样例：近 1 小时 6 个实测点（10 分钟一颗）+ 1 个空窗 gap（不画 0）。 */
export function mockTpsPointsResult(
  _selection?: TpsSelection | null,
  viewRange?: TpsViewRange | null
): TpsPointsResult {
  const now = Date.now();
  const since =
    viewRange === "2m"
      ? now - 120_000
      : viewRange === "10m"
        ? now - 600_000
        : viewRange === "today"
          ? now - 12 * 3_600_000
          : now - 3_600_000;
  const base = {
    modelMs: 45_200,
    toolMs: 8_100,
    avgFirstTokenMs: 1_230,
    sampleCount: 12,
    ttftSampleCount: 9,
    candidateCount: 15,
    timedModelCount: 14,
    timedToolCount: 6,
    failedCount: 2,
    cancelledCount: 1,
    missingTimingCount: 0,
    method: "stream-observed" as const,
    outputScope: "providerReported" as const,
    quality: "normal" as const,
    seriesKey: mockTpsSeriesKey(),
    windowMs: 120_000,
    runId: "mock-run-1",
    trigger: "scheduled" as const,
  };
  const point = (minAgo: number, tps: number | null) => ({
    ...base,
    tps,
    sumOutputTokens: tps === null ? 0 : 3_888,
    sumGenerationMs: tps === null ? 0 : 45_000,
    ttftSumMs: tps === null ? null : 11_070,
    latestEndedAt: tps === null ? null : now - minAgo * 60_000,
    ageMs: tps === null ? null : minAgo * 60_000,
    pointId: `mock-${minAgo}`,
    sampledAt: now - minAgo * 60_000,
    status: (tps === null ? "gap" : "value") as "gap" | "value",
    // mock 为可见态 60 秒节奏（独立复核 R11：前端按点自带节奏判缺计划点）
    cadenceMs: 60_000,
    sampledKeys: tps === null ? [] : ["mock-key-1", "mock-key-2"],
  });
  const all = [
    point(55, 82.1),
    point(44, 91.7),
    point(33, null),
    point(22, 78.4),
    point(11, 88.9),
    point(6, 84.2),
    point(1, 86.4),
  ];
  return {
    disabled: false,
    knownSeries: [mockTpsSeriesKey()],
    points: all.filter((p) => p.sampledAt > since),
    rangeSinceMs: since,
  };
}

export function mockTpsRefresh(): {
  refreshed: boolean;
  reason: string | null;
  snapshot: TpsSnapshotResult;
} {
  return { refreshed: true, reason: null, snapshot: mockTpsSnapshotResult() };
}

export function mockTpsHeartbeat(args?: { visible?: boolean }): { mode: string } {
  return { mode: args?.visible ? "foreground" : "background" };
}

/** 预览样例：一个普通键 + 一个敏感统计 header（脱敏/指纹）。 */
export function mockTpsInstallPreview(tool?: string | null): TpsInstallPreview {
  const resolved = tool ?? "claude";
  const preview: TpsInstallPreview = {
    previewId: `mock-preview-${resolved}`,
    tool: resolved,
    settingsPath: `/home/mock/.${resolved}/settings.json`,
    expiresAtMs: Date.now() + 600_000,
    entries: [
      {
        key: "env.TUVIS_TELEMETRY_ENDPOINT",
        oldExists: false,
        oldMasked: null,
        oldFingerprint: null,
        plannedMasked: "http://127.0.0.1:47181/v1/traces",
        conflict: false,
      },
      {
        key: "env.OTEL_EXPORTER_OTLP_HEADERS",
        oldExists: true,
        oldMasked: "[redacted ab12cd34ef56ab78]",
        oldFingerprint: "ab12cd34ef56ab78",
        plannedMasked: "[redacted 1122334455667788]",
        conflict: false,
      },
    ],
    conflictKeys: [],
  };
  tpsPreviews.push(preview);
  return preview;
}

/** 应用：previewId 不在册 → 与真实现同码同 detail 前缀拒绝；回执敏感值为「已脱敏」标记。 */
export async function mockTpsInstallApply(
  previewId?: string,
  choice?: TpsInstallChoice
): Promise<TpsInstallReceipt> {
  const hit = tpsPreviews.find((p) => p.previewId === previewId);
  if (!hit) {
    return Promise.reject({
      code: "usage-settings-invalid",
      detail: "tps-install-preview-not-found: mock preview not found",
      reason: "preview-not-found",
    });
  }
  return {
    tool: hit.tool,
    appliedAtMs: Date.now(),
    choice: choice ?? "append-only",
    entries: hit.entries.map((e) => ({
      key: e.key,
      oldExists: e.oldExists,
      oldValue: null,
      installedValue: e.key.includes("HEADERS") ? "[已脱敏]" : e.plannedMasked,
      oldFingerprint: e.oldFingerprint,
    })),
    receiver: hit.tool === "claude" ? { port: 47181 } : null,
  };
}

export async function mockTpsUninstall(): Promise<null> {
  return null;
}

/** 测试 / 页面初始化时复位（预览在册表清空）。 */
export function resetTpsMockState(): void {
  tpsPreviews = [];
  mockTokenizerEstimateEnabled = true;
}

// ── V2 速度 dashboard（2026-10-26 计划 Task 9）────────────────────────────────
// 形状与 src/types/speed.ts / Rust v2/model.rs（serde camelCase）对齐；可空字段显式 null。
// 夹具同样遵守「未知不填 0」：n=0 ⇒ value=null，绝不冒充 0 速度；Codex 的 TTFT 不伪造。

/** Codex stream 缺口 token（与 Rust v2/query.rs 的 CODEX_STREAM_GAP_REASON 逐字一致）。
 *  注：该 token 含冒号，不能裸调 `t()` 消费（i18next 默认把 `:` 解析为命名空间分隔符）——
 *  翻译一律走 `src/lib/speed/view.ts` 的 `translateSpeedReason`（契约层唯一合法出口，
 *  内部已处理 nsSeparator 并对未知 token 原样降级；见 locales 的 speed.reason 节）。 */
export const MOCK_SPEED_CODEX_STREAM_REASON = "stream-gap:insufficient-generation-timing";

/** 静态能力表（与 Rust `static_capabilities` 同构：codex 是唯一 stream 缺失源）。 */
export function mockSpeedCapabilities(source: string): SpeedCapabilities {
  return source === "codex"
    ? {
        stream: false,
        response: true,
        streamReason: MOCK_SPEED_CODEX_STREAM_REASON,
        responseReason: null,
        tokenizerEstimate: true,
        tokenizerEstimateReason: null,
      }
    : {
        stream: true,
        response: true,
        streamReason: null,
        responseReason: null,
        tokenizerEstimate: false,
        tokenizerEstimateReason: "unsupported-source",
      };
}

/** 档位 → 窗长 ms（与 Rust SpeedRange::window_ms 逐字：15m/1h/5h/24h）。 */
export function mockSpeedWindowMs(range: SpeedRange): number {
  switch (range) {
    case "15m":
      return 15 * 60_000;
    case "5h":
      return 5 * 3_600_000;
    case "24h":
      return 24 * 3_600_000;
    default:
      return 3_600_000; // 1h（默认档）
  }
}

/** 档位 → 桶宽 ms（与 Rust SpeedRange::bucket_width_ms 逐字：1m/5m/10m/1h）。 */
function mockSpeedBucketWidthMs(range: SpeedRange): number {
  switch (range) {
    case "15m":
      return 60_000;
    case "5h":
      return 10 * 60_000;
    case "24h":
      return 3_600_000;
    default:
      return 5 * 60_000; // 1h（默认档）
  }
}

function speedRate(
  value: number | null,
  outputTokens: number,
  durationMs: number,
  sampleCount: number
): SpeedRate {
  return { value, outputTokens, durationMs, sampleCount };
}

/** 空指标（全零计数 + 可空位 null）：空桶不推算速度（Spec §8.3）。 */
export function emptySpeedMetrics(): SpeedMetrics {
  const none = speedRate(null, 0, 0, 0);
  return {
    stream: none,
    response: none,
    tokenizerEstimate: none,
    bodyObservedMs: null,
    shortWindowCount: 0,
    smallSampleCount: 0,
    avgFirstTokenMs: null,
    ttftSampleCount: 0,
    modelMs: null,
    toolMs: null,
    candidateCount: 0,
    failedCount: 0,
    cancelledCount: 0,
    missingTimingCount: 0,
    sessionCount: 0,
    latestStreamEndedAt: null,
    latestResponseEndedAt: null,
    outputScope: "unknown",
    scopeMixed: false,
  };
}

/** 七来源样本（六原生双值 + Codex 仅 response）：每条带上不同的边界形态——
 *  kimi 混 scope、dsh 无工具时长、claude 带渠道、Codex 全套响应侧字段。 */
export function mockSpeedSeries(now: number): SpeedSeriesSummary[] {
  const s = (
    tool: string,
    model: string,
    channel: string | null,
    method: SpeedSeriesSummary["seriesKey"]["method"],
    over: Partial<SpeedMetrics>
  ): SpeedSeriesSummary => ({
    seriesKey: { tool, model, channel, method, referenceProfileId: null },
    metrics: {
      ...emptySpeedMetrics(),
      outputScope: "providerReported",
      sessionCount: 3,
      ...over,
    },
  });
  return [
    // 原生双值样板：流/响应两套独立 n + TTFT
    s("zcode", "glm-5.3-flash", null, "stream-observed", {
      stream: speedRate(86.4, 3_888, 45_000, 12),
      response: speedRate(62.1, 3_888, 62_600, 10),
      avgFirstTokenMs: 1_230,
      ttftSampleCount: 9,
      modelMs: 45_200,
      toolMs: 8_100,
      candidateCount: 15,
      failedCount: 2,
      cancelledCount: 1,
      latestStreamEndedAt: now - 40_000,
      latestResponseEndedAt: now - 52_000,
    }),
    // toolMs=null（工具归属不唯一 ⇒ null，不填 0）
    s("dsh", "doubao-seed-1.6", null, "client-native", {
      stream: speedRate(41.7, 2_100, 50_400, 6),
      response: speedRate(33.2, 2_100, 63_200, 6),
      avgFirstTokenMs: 2_870,
      ttftSampleCount: 5,
      modelMs: 50_400,
      toolMs: null,
      outputScope: "exclusiveOutput",
      sessionCount: 2,
      latestStreamEndedAt: now - 8 * 60_000,
      latestResponseEndedAt: now - 8 * 60_000,
    }),
    // 混 scope：scopeMixed=true 且口径折算 unknown
    s("kimi", "kimi-k2", null, "native-event-approx", {
      stream: speedRate(74.9, 5_240, 69_900, 9),
      response: speedRate(55.6, 5_240, 94_200, 9),
      avgFirstTokenMs: 1_760,
      ttftSampleCount: 7,
      modelMs: 69_900,
      toolMs: null,
      outputScope: "unknown",
      scopeMixed: true,
      latestStreamEndedAt: now - 3 * 60_000,
      latestResponseEndedAt: now - 3 * 60_000,
    }),
    s("workbuddy", "claude-sonnet-4-5", null, "client-native", {
      stream: speedRate(58.3, 1_940, 33_300, 5),
      response: speedRate(47.9, 1_940, 40_500, 5),
      avgFirstTokenMs: 3_120,
      ttftSampleCount: 4,
      modelMs: 33_300,
      toolMs: 6_400,
      latestStreamEndedAt: now - 21 * 60_000,
      latestResponseEndedAt: now - 21 * 60_000,
    }),
    // 带渠道的 series（channel 参与身份区分）
    s("claude", "claude-sonnet-4-5", "console-proxy", "client-native", {
      stream: speedRate(71.2, 2_730, 38_300, 7),
      response: speedRate(58.8, 2_730, 46_400, 7),
      avgFirstTokenMs: 2_010,
      ttftSampleCount: 6,
      modelMs: 38_300,
      toolMs: 9_800,
      latestStreamEndedAt: now - 12 * 60_000,
      latestResponseEndedAt: now - 12 * 60_000,
    }),
    // 小样本（输出合计 < 50 → 前端标小样本）
    s("opencode", "glm-4.7", null, "stream-observed", {
      stream: speedRate(92.0, 31, 337, 1),
      response: speedRate(61.3, 31, 506, 1),
      avgFirstTokenMs: 980,
      ttftSampleCount: 1,
      modelMs: 337,
      toolMs: null,
      sessionCount: 1,
      latestStreamEndedAt: now - 47 * 60_000,
      latestResponseEndedAt: now - 47 * 60_000,
    }),
    // Codex：stream 无值（n=0 ⇒ null），response 有值；TTFT 不伪造（null/0）
    s("codex", "gpt-5-codex", null, "log-boundary-approx", {
      stream: speedRate(null, 0, 0, 0),
      response: speedRate(41.3, 1_200, 29_000, 5),
      avgFirstTokenMs: null,
      ttftSampleCount: 0,
      modelMs: 29_000, // 响应累计用时（日志近似）
      toolMs: null,
      outputScope: "includesReasoning",
      sessionCount: 2,
      latestStreamEndedAt: null,
      latestResponseEndedAt: now - 70_000,
    }),
  ];
}

let mockTokenizerEstimateEnabled = true;
export function setMockTokenizerEstimateEnabled(enabled: boolean): void {
  mockTokenizerEstimateEnabled = enabled;
}

/** 七来源视图：状态/安装/成因 token 各覆盖一态（与 Rust resolve_source_views 的折算矩阵对应）。 */
export function mockSpeedSourceStates(now: number): SpeedSourceView[] {
  const view = (v: Omit<SpeedSourceView, "estimateState">): SpeedSourceView => ({
    ...v,
    estimateState: {
      supported: v.source === "codex",
      enabled: mockTokenizerEstimateEnabled,
      observing: false,
      reason:
        v.source === "codex"
          ? mockTokenizerEstimateEnabled
            ? "not-observing"
            : "source-disabled"
          : "unsupported-source",
      lastRecordAt: null,
      referenceProfileId:
        v.source === "codex"
          ? "130715968c7e5a1800cc41cc56469ed47d2aa5d831044b582ad4bd1de95564c5"
          : null,
      encoding: v.source === "codex" ? "o200k_base" : null,
      ruleVersion: v.source === "codex" ? 1 : null,
      resourceSha256:
        v.source === "codex"
          ? "446a9538cb6c348e3516120d7c08b09f57c36495e2acfffe59a5bf8b0cfb1a2d"
          : null,
      modelSource: v.source === "codex" ? "turn-config-or-unknown" : null,
    },
  });
  return [
    view({
      source: "zcode",
      status: "ready",
      installed: true,
      capabilities: mockSpeedCapabilities("zcode"),
      lastRecordAt: now - 40_000,
      reason: null,
      detail: null,
    }),
    view({
      source: "dsh",
      status: "ready",
      installed: true,
      capabilities: mockSpeedCapabilities("dsh"),
      lastRecordAt: now - 8 * 60_000,
      reason: null,
      detail: null,
    }),
    view({
      source: "kimi",
      status: "needs-check",
      installed: true,
      capabilities: mockSpeedCapabilities("kimi"),
      lastRecordAt: now - 3 * 60_000,
      reason: "parser-errors",
      detail: "parser-errors=3; unparseable assistant blocks in batch",
    }),
    view({
      source: "workbuddy",
      status: "ready",
      installed: true,
      capabilities: mockSpeedCapabilities("workbuddy"),
      lastRecordAt: now - 21 * 60_000,
      reason: null,
      detail: null,
    }),
    view({
      source: "claude",
      status: "unconfigured",
      installed: false,
      capabilities: mockSpeedCapabilities("claude"),
      lastRecordAt: null,
      reason: "not-installed",
      detail: null,
    }),
    view({
      source: "opencode",
      status: "await-restart",
      installed: true,
      capabilities: mockSpeedCapabilities("opencode"),
      lastRecordAt: null,
      reason: "await-restart",
      detail: null,
    }),
    view({
      source: "codex",
      status: "ready", // Codex = Ready + stream=false（能力位承载缺口，不降级整体状态）
      installed: true,
      capabilities: mockSpeedCapabilities("codex"),
      lastRecordAt: now - 70_000,
      reason: null,
      detail: null,
    }),
  ];
}

/** 桶序列：满桶按本地墙钟对齐 + 首尾裁剪出部分桶；中间恰留一个全空桶（不推算速度）。 */
function mockSpeedBuckets(range: SpeedRange, now: number, onlyResponse: boolean): SpeedBucket[] {
  const width = mockSpeedBucketWidthMs(range);
  const from = now - mockSpeedWindowMs(range);
  const firstAligned = Math.floor(from / width) * width + width;
  const spans: { startMs: number; endMs: number; isPartialBucket: boolean }[] = [];
  if (firstAligned > from) {
    spans.push({ startMs: from, endMs: firstAligned, isPartialBucket: true });
  }
  for (let start = firstAligned; start < now; start += width) {
    const end = start + width;
    spans.push({ startMs: start, endMs: Math.min(end, now), isPartialBucket: end > now });
  }
  const emptyAt = Math.floor(spans.length / 2);
  return spans.map((span, i) => {
    // 空桶：全零计数（value=null，Spec §8.3「空桶不推算速度」）
    if (i === emptyAt) {
      return { ...span, metrics: emptySpeedMetrics() };
    }
    // 末桶（部分桶）样本更少：边缘未满不代表覆盖缺失
    const tail = span.isPartialBucket ? 1 : 2;
    const step = i % 5;
    const tokens = (480 + step * 40) * tail;
    const response: SpeedRate = speedRate(
      52 + step * 2.7,
      tokens,
      (18_000 + step * 1_000) * tail,
      tail
    );
    const stream: SpeedRate = onlyResponse
      ? speedRate(null, 0, 0, 0)
      : speedRate(78 + step * 3.4, tokens, 15_000 * tail, tail);
    return {
      ...span,
      metrics: {
        ...emptySpeedMetrics(),
        stream,
        response,
        avgFirstTokenMs: onlyResponse ? null : 1_400 + step * 90,
        ttftSampleCount: onlyResponse ? 0 : tail,
        modelMs: 15_000 * tail,
        outputScope: "providerReported",
        latestStreamEndedAt: onlyResponse ? null : span.endMs,
        latestResponseEndedAt: span.endMs,
      },
    };
  });
}

function defaultSpeedQuery(): SpeedDashboardQuery {
  return {
    range: "1h",
    selection: null,
    metricMode: "stream",
    toolId: null,
    search: "",
    sort: "tool",
  };
}

/** 速度 dashboard 样例（浏览器 mock 与 vitest 同源；`now` 可注入以便测试确定性）。
 *  与后端 `v2/query.rs` 同口径（防 Task 10 从 mock 学到错误预期——**规格以后端为准**）：
 *  - range 决定桶几何（1m/5m/10m/1h + 首尾部分桶）；
 *  - toolId / search 过滤 series；search = 字面子串（后端为 SQLite LIKE：转义
 *    `%`/`_`/`\` 后匹配、ASCII 大小写不敏感；mock 以 toLowerCase 近似，差异仅限非 ASCII）；
 *  - **series 顺序由 sort + metricMode 决定**（复用 `view.sortSeries`，与后端 sort_series
 *    同语义：rate 按当前模式降序、无数值排末；差异仅在并列回退的末位 method 位，后端
 *    的回退元组不含 method）；快照**恒带双率**不裁剪——metricMode 只影响排序与前端显示；
 *  - selection 只在筛选后的集合保留，否则回退排序第一（后端 selected_series 同款回退），
 *    桶只为该选中 series 计算。 */
export function mockSpeedDashboard(
  query?: SpeedDashboardQuery,
  now: number = Date.now()
): SpeedDashboardSnapshot {
  const q = query ?? defaultSpeedQuery();
  if (q.metricMode === "tokenizer-estimate") {
    return {
      asOf: now,
      rangeFrom: now - mockSpeedWindowMs(q.range),
      rangeTo: now,
      disabled: false,
      sourceStates: mockSpeedSourceStates(now),
      series: [],
      selectedSeries: q.selection,
      buckets: [],
    };
  }
  const all = mockSpeedSeries(now);
  // 后端 search：source/model 的字面子串（LIKE 转义通配符、ASCII 大小写不敏感）
  const needle = q.search.trim().toLowerCase();
  const list = all.filter((item) => {
    if (q.toolId !== null && item.seriesKey.tool !== q.toolId) return false;
    if (needle !== "") {
      const hay = `${item.seriesKey.tool} ${item.seriesKey.model}`.toLowerCase();
      if (!hay.includes(needle)) return false;
    }
    return true;
  });
  // 排序与后端 sort_series 同语义（sort + metricMode 服务端排序，前端按返回序直出）
  const sorted = sortSeries(list, q.sort, q.metricMode);
  // 选择：只在筛选后的 series 集保留，否则排序第一，无匹配 None（后端同款回退）
  const selected = q.selection
    ? sorted.find((item) => seriesKeyId(item.seriesKey) === seriesKeyId(q.selection!))
    : undefined;
  const bucketSource = selected ?? sorted[0];
  const buckets: SpeedBucket[] = bucketSource
    ? mockSpeedBuckets(
        q.range ?? "1h",
        now,
        !bucketSource.metrics.stream.sampleCount && bucketSource.metrics.response.sampleCount > 0
      )
    : [];
  return {
    asOf: now,
    rangeFrom: now - mockSpeedWindowMs(q.range ?? "1h"),
    rangeTo: now,
    disabled: false,
    sourceStates: mockSpeedSourceStates(now),
    series: sorted,
    selectedSeries: bucketSource ? bucketSource.seriesKey : null,
    buckets,
  };
}
