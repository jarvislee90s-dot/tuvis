// D 卡模型卡片（2026-10-20 计划 §4.3；同日用户裁决：每条模型一张卡片、明细包在卡片内、默认展开）。
//
// 纪律：
//  * 卡片主行五列 = 显示供应商/自定义模型名 | 估价 | 总 Token | 缓存命中率 | 计费详情；
//    列宽 `minmax(0,1fr) auto auto auto auto`，容器 `overflow-x-hidden`，长名 `truncate` + title
//    ——任何内容宽度下都不出现横向滚动；
//  * 列头/明细列头一律 `text-foreground font-medium`（用户要求的黑色实体字）；
//  * 估价列按显示币种取后端算好的 USD/CNY：unpriced/null → 「—（未估价）」（缺价绝不显示 0.00）；
//    partial → 「已估价部分 X」+ 该币种覆盖率；经汇率换算的金额加虚线下划线；
//  * 展开详情 = `UsageCostDetailGrid` 四行三列小表 + 小字区（归一化模型 + 快照获取时间一行、
//    不准确原因 `·` 一行、pricingBasis 文案、用户覆盖价徽标）；明细**在卡片内部**；
//  * 按渠道 = 渠道组段（组头 = 显示名 / i18n 键，**无金额小计**，行名不带渠道前缀，
//    unassigned/ambiguous 保留工具 / 原始证据上下文）；平铺（按模型）= 行名含供应商名；
//  * 契约保留：无全局费用总额、无渠道金额小计、`usage-cost-*` 前缀 testid 沿用。
import { useState } from "react";
import { ChevronDown, ChevronRight } from "lucide-react";
import { Button } from "@/components/ui/button";
import { ConvertedPrice } from "@/components/usage/ConvertedPrice";
import { UsageCostDetailGrid } from "@/components/usage/UsageCostDetailGrid";
import { costChannelLabel } from "@/lib/usage/costRows";
import { groupDisplayName } from "@/lib/usage/distributionV2";
import { EM_DASH, fmtDateTime, fmtPct, fmtTokens, usageAgentLabel } from "@/lib/usage/format";
import { getLang } from "@/lib/usage/lang";
import { formatNativeMoney, useDisplayCurrency } from "@/lib/usage/displayCurrency";
import type { TFn } from "@/lib/usage/range";
import type { CostRow, DistributionGroup, UsageCostGroup } from "@/types/usageV2";

export interface CostTableItem {
  row: CostRow;
  /** 渠道显示名（已知渠道名，或由调用方翻译好的 unassigned/ambiguous） */
  channelName: string;
}

export interface UsageCostTableGroup {
  key: string;
  label: string;
  items: CostTableItem[];
}

export interface UsageCostTableProps {
  t: TFn;
  groups: UsageCostTableGroup[];
  /** 平铺（按模型视图）：不渲染渠道组段，行名含供应商名 */
  flat?: boolean;
}

/** 五列主栅格：名称（可截断）| 估价 | 总 Token | 缓存命中率 | 计费详情。 */
const TABLE_GRID_COLS = "grid grid-cols-[minmax(0,1fr)_auto_auto_auto_auto] items-baseline gap-x-3";

/**
 * 原始 provider 证据面：优先使用后端返回的完整去重列表（多个原始 provider 全部展示），
 * 旧形状/测试夹具缺失该字段时回退单值，不把单个 provider 冒充完整证据。
 */
function observedEvidenceOf(row: CostRow): string | null {
  const list = row.observedProviders ?? [];
  if (list.length > 0) return list.join(", ");
  return row.identity.observedProvider;
}

/** 未指定/可能混合行：行首追加工具上下文；已知渠道只显示显示名。 */
function displayNameOf(row: CostRow, channelName: string): string {
  const tools = [...new Set(row.sourceIds)].map(usageAgentLabel).join(", ");
  if (row.channelKind === "unassigned") {
    return tools ? `${channelName} · ${tools}` : channelName;
  }
  if (row.channelKind === "ambiguous") {
    const context = observedEvidenceOf(row) ?? tools;
    return context ? `${channelName} · ${context}` : channelName;
  }
  return channelName;
}

/**
 * 行内上下文的**结构化**类型（2026-12-09 末轮）：
 * `kind` 明确区分「这是原始 provider 证据」还是「这就是工具身份」，
 * 去重只看结构，不做任何 provider 文本匹配（避免 `CodexClaude` 这类字符串误判）。
 */
interface RowContext {
  text: string;
  kind: "provider" | "tool";
  /** kind === "tool" 时的工具 id（去重比较的唯一依据） */
  toolIds: string[];
}

/**
 * 渠道组段内行名的上下文部分（不含渠道名）：
 * 已知渠道返回 null（渠道由组头给出）；unassigned 是工具上下文、ambiguous 优先原始
 * provider 证据（缺证据才退回工具上下文）——两者 kinds 不同，供展示与去重分别使用。
 */
function getRowContext(row: CostRow): RowContext | null {
  const toolIds = [...new Set(row.sourceIds)];
  const tools = toolIds.map(usageAgentLabel).join(", ");
  if (row.channelKind === "unassigned") {
    return tools ? { text: tools, kind: "tool", toolIds } : null;
  }
  if (row.channelKind === "ambiguous") {
    const evidence = observedEvidenceOf(row);
    if (evidence) return { text: evidence, kind: "provider", toolIds: [] };
    return tools ? { text: tools, kind: "tool", toolIds } : null;
  }
  return null;
}

function reasonText(reason: string, t: TFn): string {
  const key = `usage.cost.reason.${reason}`;
  const text = t(key);
  return text === key ? reason : text;
}

/**
 * 参考价行的标签：只有「真正参与计价」的 reference 才标「价格来源」。
 *
 * 可可靠区分的情形：`pricingBasis === "insufficient"` 且无价格快照 ⇒ 该 reference
 * 未产出任何金额。此时若 `normalizedModelId` 也为空（后端的目录未命中路径只保留候选
 * reference，不设归一化模型/快照），标「未命中的价格引用」；其余无法进一步区分的
 * （例如目录条目存在但四项费率全空）保守标「价格参考」，都不冒充实际价格来源。
 */
function pricingReferenceLabel(row: CostRow, t: TFn): string {
  const reference = row.pricingReference;
  const unpricedNoSnapshot =
    reference !== null && row.pricingBasis === "insufficient" && row.pricingSnapshotId === null;
  if (!unpricedNoSnapshot) return t("usage.cost.pricingSource");
  return row.normalizedModelId === null
    ? t("usage.cost.pricingReferenceMiss")
    : t("usage.cost.pricingReferenceCandidate");
}

interface UsageCostCardRowProps {
  row: CostRow;
  channelName: string;
  t: TFn;
  /** 平铺（按模型）行名含渠道名；渠道组段内行名只留模型 + 上下文 */
  showChannelName: boolean;
  /**
   * 分组表消歧前缀（工具来源）：同组内同一模型由多个工具贡献时传工具身份
   * （id 用于结构化去重、label 用于展示），让两条同名模型明细可区分。
   */
  toolPrefix?: { toolId: string; label: string } | null;
  /**
   * 是否在详情小字区显示参考价来源（`pricingReference.providerId / modelId`）。
   * 仅分组表打开：同组多工具同模型时，参考价身份是区分「为什么两条明细价格不同」的证据；
   * 旧单表保持既有小字口径（价格来源整行已按 2026-10-20 裁决移除）。
   */
  showPricingReference?: boolean;
}

/** 单条费用行卡片（2026-12-09 Task 5 起导出供分组费用表的组内明细复用）。 */
export function UsageCostRowCard({
  row,
  channelName,
  t,
  showChannelName,
  toolPrefix = null,
  showPricingReference = false,
}: UsageCostCardRowProps) {
  const lang = getLang();
  const { currency } = useDisplayCurrency();
  const [open, setOpen] = useState(false);

  const status = currency === "cny" ? row.statusCny : row.status;
  const coverageRate = currency === "cny" ? row.coverageRateCny : row.coverageRate;
  const converted = currency === "cny" ? row.cnyConverted : row.usdConverted;
  const amount = formatNativeMoney(
    currency === "cny" ? row.estimatedCny : row.estimatedUsd,
    currency
  );
  const amountMain =
    status === "unpriced" || amount === null
      ? t("usage.cost.unpriced")
      : status === "partial"
        ? t("usage.cost.partialAmount", { amount })
        : amount;

  const rawModelId = row.identity.modelId;
  // 自定义模型名（后端按行成员一致配置解析）优先；空模型显示「未知模型」
  const modelText =
    row.displayModelName ?? (rawModelId === "" ? t("usage.label.unknownModel") : rawModelId);
  const displayName = displayNameOf(row, channelName);
  const context = getRowContext(row);
  const baseName = showChannelName
    ? `${displayName} / ${modelText}`
    : context
      ? `${context.text} / ${modelText}`
      : modelText;
  // 组内同模型多工具消歧：只有上下文**结构上是同一工具身份**时才省略前缀；
  // provider 证据（哪怕文本恰好含工具名）永不抑制（结构化比较，不做文本匹配）。
  const contextIsSameTool =
    toolPrefix !== null &&
    context?.kind === "tool" &&
    context.toolIds.length === 1 &&
    context.toolIds[0] === toolPrefix.toolId;
  const rowName = toolPrefix && !contextIsSameTool ? `${toolPrefix.label} / ${baseName}` : baseName;

  // title 保留完整原始 provider 证据与完整原始模型（缩写/自定义名都不丢证据）；
  // ambiguous 的 provider 已进首上下文，不再重复；组内混入空 provider 行时显式提示。
  const evidence = observedEvidenceOf(row);
  const unlabeled =
    row.hasEmptyProvider && (row.observedProviders?.length ?? 0) > 0
      ? t("usage.cost.unlabeledSource")
      : null;
  const rawIdentity = [row.channelKind === "ambiguous" ? null : evidence, unlabeled, rawModelId]
    .filter((part): part is string => Boolean(part))
    .join(" / ");
  const fullName = rawIdentity ? `${displayName} / ${rawIdentity}` : displayName;

  const detailsId = `usage-cost-details-${row.key}`;

  return (
    <div
      className="border-border rounded-md border p-2.5"
      data-testid={`usage-cost-card-${row.key}`}
    >
      <div className="contents" data-testid={`usage-cost-row-${row.key}`}>
        <div className={TABLE_GRID_COLS}>
          <span className="flex min-w-0 items-center gap-1">
            <span
              data-testid={`usage-cost-name-${row.key}`}
              className="min-w-0 truncate font-medium"
              title={fullName}
            >
              {rowName}
            </span>
            {row.priceRuleKind === "time" ? (
              <span
                data-testid={`usage-cost-time-badge-${row.key}`}
                className="shrink-0 rounded-full border border-amber-500/40 bg-amber-500/10 px-1.5 py-px text-[10px] text-amber-700 dark:text-amber-300"
                title={t("usage.cost.timeRuleHint")}
              >
                {t("usage.cost.timeRule")}
              </span>
            ) : null}
          </span>
          <span data-testid={`usage-cost-amount-${row.key}`} className="text-right tabular-nums">
            <ConvertedPrice
              converted={converted && amountMain !== t("usage.cost.unpriced")}
              hint={t("usage.cost.convertedPriceHint")}
            >
              <span className="whitespace-nowrap">{amountMain}</span>
            </ConvertedPrice>
            {status === "partial" && coverageRate !== null ? (
              <span
                data-testid={`usage-cost-coverage-${row.key}`}
                className="text-muted-foreground block text-xs whitespace-nowrap"
              >
                {t("usage.cost.coverage")} {fmtPct(coverageRate)}
              </span>
            ) : null}
          </span>
          <span
            data-testid={`usage-cost-token-${row.key}`}
            className="text-muted-foreground text-right text-xs whitespace-nowrap tabular-nums"
          >
            {fmtTokens(row.tokenUsage, lang)}
          </span>
          <span
            data-testid={`usage-cost-hit-${row.key}`}
            className="text-muted-foreground text-right text-xs whitespace-nowrap tabular-nums"
          >
            {row.cacheHitRate === null ? EM_DASH : fmtPct(row.cacheHitRate)}
          </span>
          <span className="text-right">
            <Button
              size="xs"
              variant="ghost"
              className="text-muted-foreground hover:text-foreground h-6 px-1"
              aria-expanded={open}
              aria-controls={detailsId}
              data-testid={`usage-cost-table-detail-toggle-${row.key}`}
              onClick={() => setOpen((v) => !v)}
            >
              {open ? (
                <ChevronDown className="h-3.5 w-3.5" aria-hidden="true" />
              ) : (
                <ChevronRight className="h-3.5 w-3.5" aria-hidden="true" />
              )}
              {t("usage.cost.details")}
            </Button>
          </span>
        </div>
        {/* 展开详情：常驻 DOM、收起时 hidden（与旧原生 details 的 DOM 契约一致，
            下游测试/无障碍可在收起态定位区域；展开态由按钮 aria-expanded 表达） */}
        <div
          id={detailsId}
          data-testid={detailsId}
          hidden={!open}
          className="mt-2 space-y-1.5 rounded-md border p-2 text-xs"
        >
          <UsageCostDetailGrid row={row} t={t} />
          <p
            data-testid={`usage-cost-table-footnote-${row.key}`}
            className="text-muted-foreground text-[11px]"
          >
            {t("usage.cost.normalizedModel")}{" "}
            <span className="font-mono">{row.normalizedModelId ?? EM_DASH}</span>
            {" · "}
            {t("usage.cost.priceUpdated")}{" "}
            {row.priceUpdatedAt === null ? EM_DASH : fmtDateTime(row.priceUpdatedAt)}
          </p>
          {showPricingReference ? (
            <p
              data-testid={`usage-cost-table-reference-${row.key}`}
              className="text-muted-foreground text-[11px]"
            >
              {pricingReferenceLabel(row, t)}{" "}
              <span className="font-mono">
                {row.pricingReference
                  ? `${row.pricingReference.providerId} / ${row.pricingReference.modelId}`
                  : EM_DASH}
              </span>
            </p>
          ) : null}
          {row.reasons.length > 0 ? (
            <p
              data-testid={`usage-cost-table-reasons-${row.key}`}
              className="text-muted-foreground text-[11px]"
            >
              {t("usage.costTable.reasonsLine")}：
              {row.reasons.map((reason) => reasonText(reason, t)).join(" · ")}
            </p>
          ) : null}
          <p className="text-muted-foreground text-[11px]">
            {row.pricingBasis === "userOverride"
              ? t("usage.cost.userOverride")
              : row.pricingBasis === "baseCurrent"
                ? t("usage.cost.baseCurrent")
                : t("usage.cost.insufficient")}
          </p>
          {row.priceOverride ? (
            <span
              data-testid={`usage-cost-override-${row.key}`}
              className="inline-block rounded border px-1 text-[11px]"
            >
              {t("usage.cost.priceOverride")}
            </span>
          ) : null}
          {row.priceRuleKind === "time" && row.timeBreakdown ? (
            <p
              data-testid={`usage-cost-time-breakdown-${row.key}`}
              className="text-[11px] text-amber-700 dark:text-amber-300"
            >
              {t("usage.cost.timeBreakdown", {
                peak: fmtTokens(row.timeBreakdown.peakTokens, lang),
                offpeak: fmtTokens(row.timeBreakdown.offpeakTokens, lang),
                fallback: fmtTokens(row.timeBreakdown.dailyFallbackTokens, lang),
              })}
            </p>
          ) : null}
        </div>
      </div>
    </div>
  );
}

export function UsageCostTable({ t, groups, flat = false }: UsageCostTableProps) {
  return (
    <div data-testid="usage-cost-table-scroll" className="space-y-2 overflow-x-hidden">
      <div
        id="usage-cost-rows"
        data-testid={flat ? "usage-cost-models" : "usage-cost-groups"}
        className="space-y-3"
      >
        {/* 列头五列（顺序即口径；实体字，2026-10-20 用户裁决） */}
        <div
          data-testid="usage-cost-table-header"
          className={`${TABLE_GRID_COLS} text-foreground border-b px-2.5 pb-1 text-xs font-medium`}
        >
          <span data-testid="usage-cost-table-col-name">{t("usage.costTable.colName")}</span>
          <span data-testid="usage-cost-table-col-amount" className="text-right">
            {t("usage.costTable.colAmount")}
          </span>
          <span data-testid="usage-cost-table-col-token" className="text-right">
            {t("usage.costTable.colToken")}
          </span>
          <span data-testid="usage-cost-table-col-hit" className="text-right">
            {t("usage.costTable.colHitRate")}
          </span>
          <span data-testid="usage-cost-table-col-detail" className="text-right">
            {t("usage.costTable.colDetail")}
          </span>
        </div>

        {flat
          ? groups.flatMap((group) =>
              group.items.map((item) => (
                <UsageCostRowCard
                  key={item.row.key}
                  row={item.row}
                  channelName={item.channelName}
                  t={t}
                  showChannelName
                />
              ))
            )
          : groups.map((group) => (
              <section
                key={group.key}
                data-testid={`usage-cost-group-${group.key}`}
                className="space-y-2"
              >
                {/* 组头只有显示名 / i18n 键；**无金额小计** */}
                <h3 className="text-muted-foreground px-1 text-xs font-medium">{group.label}</h3>
                <div className="space-y-2">
                  {group.items.map((item) => (
                    <UsageCostRowCard
                      key={item.row.key}
                      row={item.row}
                      channelName={item.channelName}
                      t={t}
                      showChannelName={false}
                    />
                  ))}
                </div>
              </section>
            ))}
      </div>
    </div>
  );
}

// ── 2026-12-09 Task 5：四维分组费用表 ───────────────────────────────────

export interface GroupedCostTableProps {
  t: TFn;
  groupBy: DistributionGroup;
  groups: readonly UsageCostGroup[];
}

/**
 * 分组费用表：组摘要行 + 组内明细。
 *
 * 组摘要行 = 后端已算好的**当前维度父组**摘要（`UsageCostGroup` 的 Token / 当前币种金额 /
 * 状态 / 覆盖率 / 换算标识），直接展示、前端不重算；正量缺价显示「未估价」而非 0。
 * 组下明细保留原计价上下文（模型、来源、金额、覆盖率、计费详情小表、参考价证据）。
 *
 * 纪律：
 *  * **禁止的是全卡总额或额外渠道小计**，不是当前维度行金额——组摘要就是所选维度的行；
 *  * 组摘要不提供展开控件；展开原明细仍由每条明细行的「计费详情」完成；
 *  * 组次序由调用方（`costGroupsView`）决定，表内不重排；
 *  * 组头已给渠道/模型上下文（渠道维与模型维），行名只留模型 + 未指定/混合上下文；
 *    工具/项目维行名保留完整「渠道 / 模型」；
 *  * 同组同模型由多个工具贡献时，明细行名加工具来源前缀（Codex / Claude）消歧，
 *    并在详情小字区显示 `pricingReference` 参考价证据。
 */
export function GroupedCostTable({ t, groupBy, groups }: GroupedCostTableProps) {
  const showChannelName = groupBy === "tool" || groupBy === "project";
  return (
    <div data-testid="usage-cost-table-scroll" className="space-y-2 overflow-x-hidden">
      <div id="usage-cost-rows" data-testid="usage-cost-groups" className="space-y-3">
        <div
          data-testid="usage-cost-table-header"
          className={`${TABLE_GRID_COLS} text-foreground border-b px-2.5 pb-1 text-xs font-medium`}
        >
          <span data-testid="usage-cost-table-col-name">{t(`usage.costTable.dim.${groupBy}`)}</span>
          <span data-testid="usage-cost-table-col-amount" className="text-right">
            {t("usage.costTable.colAmount")}
          </span>
          <span data-testid="usage-cost-table-col-token" className="text-right">
            {t("usage.costTable.colToken")}
          </span>
          <span data-testid="usage-cost-table-col-hit" className="text-right">
            {t("usage.costTable.colHitRate")}
          </span>
          <span data-testid="usage-cost-table-col-detail" className="text-right">
            {t("usage.costTable.colDetail")}
          </span>
        </div>

        {groups.map((group) => {
          const toolPrefixes = ambiguousToolPrefixes(group.rows);
          return (
            <section
              key={group.key}
              data-testid={`usage-cost-group-${group.key}`}
              className="space-y-2"
            >
              <GroupSummaryRow group={group} groupBy={groupBy} t={t} />
              <div className="space-y-2">
                {group.rows.map((row) => (
                  <UsageCostRowCard
                    key={row.key}
                    row={row}
                    channelName={i18nChannelNameOf(row, t)}
                    t={t}
                    showChannelName={showChannelName}
                    toolPrefix={toolPrefixes.get(row.key) ?? null}
                    showPricingReference
                  />
                ))}
              </div>
            </section>
          );
        })}
      </div>
    </div>
  );
}

/**
 * 同组内「同一模型由多个工具贡献」时，为明细行返回工具身份（按行 key）。
 * 只处理单工具行；返回 `{ toolId, label }` 供调用方做**结构化**去重（不是文本匹配）。
 */
function ambiguousToolPrefixes(
  rows: readonly CostRow[]
): Map<string, { toolId: string; label: string }> {
  const modelTools = new Map<string, Set<string>>();
  for (const row of rows) {
    const tools = new Set(row.sourceIds);
    if (tools.size !== 1) continue;
    const model = row.identity.modelId;
    const set = modelTools.get(model) ?? new Set<string>();
    set.add([...tools][0]);
    modelTools.set(model, set);
  }
  const out = new Map<string, { toolId: string; label: string }>();
  for (const row of rows) {
    const tools = new Set(row.sourceIds);
    if (tools.size !== 1) continue;
    if ((modelTools.get(row.identity.modelId)?.size ?? 0) > 1) {
      const toolId = [...tools][0];
      out.set(row.key, { toolId, label: usageAgentLabel(toolId) });
    }
  }
  return out;
}

/** 父组摘要行：后端摘要原样展示（Token / 当前币种金额 / 状态 / 覆盖率 / 换算标识）。 */
function GroupSummaryRow({
  group,
  groupBy,
  t,
}: {
  group: UsageCostGroup;
  groupBy: DistributionGroup;
  t: TFn;
}) {
  const lang = getLang();
  const { currency } = useDisplayCurrency();
  const display = groupDisplayName(group, groupBy, t);

  const status = currency === "cny" ? group.statusCny : group.status;
  const coverageRate = currency === "cny" ? group.coverageRateCny : group.coverageRate;
  const converted = currency === "cny" ? group.cnyConverted : group.usdConverted;
  const amount = formatNativeMoney(
    currency === "cny" ? group.estimatedCny : group.estimatedUsd,
    currency
  );
  // 正量缺价不填零：无金额或未估价 → 「未估价」；部分估价只报已计价金额 + 覆盖率。
  const amountMain =
    status === "unpriced" || amount === null
      ? t("usage.cost.unpriced")
      : status === "partial"
        ? t("usage.cost.partialAmount", { amount })
        : amount;
  const statusText = t(`usage.cost.statusValue.${status}`);
  // 覆盖率只按「是否可得」判定：后端给 0 是真实覆盖 0%（必须显示），仅 null 才显示 —。
  const coverageText =
    coverageRate === null ? EM_DASH : `${t("usage.cost.coverage")} ${fmtPct(coverageRate)}`;

  return (
    <div
      data-testid={`usage-cost-group-summary-${group.key}`}
      className={`${TABLE_GRID_COLS} bg-muted/40 rounded-md border px-2.5 py-2`}
    >
      <span className="flex min-w-0 items-baseline gap-1.5">
        <span
          data-testid={`usage-cost-group-label-${group.key}`}
          className="min-w-0 truncate font-medium"
          title={display.full ?? undefined}
        >
          {display.text}
        </span>
        <span
          data-testid={`usage-cost-group-summary-status-${group.key}`}
          className="text-muted-foreground shrink-0 text-[11px] whitespace-nowrap"
        >
          {statusText}
        </span>
      </span>
      <span
        data-testid={`usage-cost-group-summary-amount-${group.key}`}
        className="text-right tabular-nums"
      >
        <ConvertedPrice
          converted={converted && amountMain !== t("usage.cost.unpriced")}
          hint={t("usage.cost.convertedPriceHint")}
        >
          <span className="whitespace-nowrap">{amountMain}</span>
        </ConvertedPrice>
        <span
          data-testid={`usage-cost-group-summary-coverage-${group.key}`}
          className="text-muted-foreground block text-xs whitespace-nowrap"
        >
          {coverageText}
        </span>
      </span>
      <span
        data-testid={`usage-cost-group-summary-token-${group.key}`}
        className="text-muted-foreground text-right text-xs whitespace-nowrap tabular-nums"
      >
        {fmtTokens(group.tokenUsage, lang)}
      </span>
      <span
        data-testid={`usage-cost-group-summary-hit-${group.key}`}
        className="text-muted-foreground text-right text-xs whitespace-nowrap tabular-nums"
      >
        {group.cacheHitRate === null ? EM_DASH : fmtPct(group.cacheHitRate)}
      </span>
      <span aria-hidden="true" />
    </div>
  );
}

/** 行内渠道名（已知渠道显示名 / 未指定与混合走 i18n 键）。 */
function i18nChannelNameOf(row: CostRow, t: TFn): string {
  const label = costChannelLabel(row);
  return label.startsWith("usage.") ? t(label) : label;
}
