// API 等效费用卡（Task 16；2026-10-20 计划 Task 7 表格重构后改壳；同日改为默认展开 + 卡片）。
// 卡头常驻标题/口径说明/同步价格/管理配置/折叠按钮。
//
// 2026-12-09 Task 5：改为**四维分组费用**（`useUsageGroupedCostsQuery`），维度固定
// 模型 → 工具 → 渠道 → 项目，默认按渠道；维度状态由页面顶层控制（独立于趋势/分布），
// 本组件单独使用时回退到自己的本地状态。
//
// 纪律：
//  * **没有全局费用总额或渠道小计**：组头只给维度展示名，不渲染组级金额；
//  * 前五组按窗口 Token 降序、同值稳定 key 升序取；展开只显示剩余组，已展示组/行不重算；
//  * 组内保留后端逐计价上下文的原始明细行（原模型、来源、金额、覆盖率与详情小表）；
//  * 展开不自动启用定价：无快照时只显示「启用」入口，用户显式点击才 `setEnabled(true)`；
//  * 表头币种快捷切换（USD/CNY，`useDisplayCurrency`）；账本/CSV 仍 USD，只换显示层；
//    币种切换不进查询键，不触发新查；
//  * 查询错误只替换本卡体并可重试，不影响 A/B/C/E；
//  * stale 快照显示日期与降级标记；行级金额与明细规则全在 `UsageCostTable`；
//  * 「管理配置」打开 `UsageConfigDialog`（设置页与 D 卡共用）。
import { useMemo, useState, type ReactNode } from "react";
import { RefreshCw } from "lucide-react";
import { Button } from "@/components/ui/button";
import { UsageConfigDialog } from "@/components/usage/UsageConfigDialog";
import { GroupedCostTable } from "@/components/usage/UsageCostTable";
import { UsageDimensionButtons } from "@/components/usage/UsageDimensionButtons";
import { UsageFold } from "@/components/usage/UsageFold";
import { usageErrMsg } from "@/components/usage/usageErrors";
import { usagePricingRefresh, usagePricingSetEnabled } from "@/lib/api/usageV2";
import { costGroupsView } from "@/lib/usage/costRows";
import { buildCostTrendLayout, costSeriesView } from "@/lib/usage/costTrend";
import { UsageCostTrendChart } from "@/components/usage/UsageCostTrendChart";
import { EM_DASH, fmtDateTime } from "@/lib/usage/format";
import { useDisplayCurrency } from "@/lib/usage/displayCurrency";
import {
  useUsageCostTrendQuery,
  useUsageGroupedCostsQuery,
  useUsagePricingEvents,
  useUsagePricingQuery,
} from "@/lib/query/queries/usageV2";
import type { TFn } from "@/lib/usage/range";
import type { UsageRange } from "@/types/usage";
import type { CostTrendView, DistributionGroup, UsageCostTrend } from "@/types/usageV2";

/** 费用卡三档共用维度：渠道 → 模型 → 全部（全部恒最右，默认）。 */
export const COST_VIEW_ORDER: readonly CostTrendView[] = ["billingProfile", "model", "total"];

/** 无图时仍逐条保留区间级证据说明，不因空态丢掉 dailyFallback / 无可用小时 / 无法落桶。 */
function emptyStateNotes(trend: UsageCostTrend, t: TFn): string[] {
  const parts: string[] = [];
  if (trend.dailyFallback) parts.push(t("usage.cost.reason.timePriceDailyFallback"));
  if (trend.noUsableHours) parts.push(t("usage.cost.trend.noUsableHours"));
  if (trend.unplaceableTokens > 0) {
    parts.push(
      t("usage.cost.trend.unplaceableShort", { n: trend.unplaceableTokens.toLocaleString() })
    );
  }
  return parts;
}

export interface UsageCostCardProps {
  range: UsageRange;
  open: boolean;
  onOpenChange(open: boolean): void;
  t: TFn;
  /**
   * 费用卡视图（页面顶层持有，与趋势/分布各自独立）；三档 billingProfile / model / total，
   * 默认 total。全部的下表仍复用 model 维度原模型组投影与逐价明细。
   */
  view?: CostTrendView;
  onViewChange?(view: CostTrendView): void;
  /**
   * 旧受控入口（页面此前传的四维 groupBy）：仅影响下表分组；新调用方请用 view。
   */
  groupBy?: DistributionGroup;
  onGroupByChange?(groupBy: DistributionGroup): void;
  /**
   * active 门控（评审 Important 2）：卡片在四页宿主里常驻挂载，页面隐藏期间传 false——
   * costs / pricing / trend 两个读查询停发（含 focus refetch）。默认 true，旧调用者行为不变。
   */
  active?: boolean;
}

export function UsageCostCard({
  range,
  open,
  onOpenChange,
  t,
  view: viewProp,
  onViewChange,
  groupBy: groupByProp,
  onGroupByChange,
  active = true,
}: UsageCostCardProps) {
  const { currency, rate, setCurrency } = useDisplayCurrency();
  const [localView, setLocalView] = useState<CostTrendView>("total");
  // 旧受控入口（groupBy/tool/project）映射为图视图；全部仍由新 view 控制。
  const derivedView: CostTrendView =
    groupByProp === "tool" || groupByProp === "project"
      ? "billingProfile"
      : (groupByProp ?? localView);
  const view = viewProp ?? derivedView;
  const setView = onViewChange ?? setLocalView;
  // 下表分组：全部视图沿用 model 原投影；旧受控 groupBy 仍优先（保持旧调用方行为）。
  const tableGroup = groupByProp ?? (view === "total" ? "model" : view);
  const setGroupBy = onGroupByChange ?? (() => {});

  // 图按当前视图查询（切换币种/展开/悬浮不换键），表按费用查询，二者异步独立。
  const trend = useUsageCostTrendQuery(range, view, rate, { enabled: active });
  // 第三参 = 设置页备用汇率（无快照汇率时后端换算用），不是显示币种。
  const costs = useUsageGroupedCostsQuery(range, tableGroup, rate, { enabled: active });
  const pricing = useUsagePricingQuery({ enabled: active });
  // 价格刷新完成/失败后失效 pricing 与 costs/trend（不轮询）
  useUsagePricingEvents();

  // Top5 展开在卡内状态（卡常驻挂载，切范围不重置）；切视图时收起，与趋势卡一致。
  const [expanded, setExpanded] = useState(false);
  const [feeExpanded, setFeeExpanded] = useState(false);
  const handleGroupByChange = (next: CostTrendView) => {
    if (next !== view) {
      setExpanded(false);
      setFeeExpanded(false);
    }
    setView(next);
    setGroupBy(next === "total" ? "model" : next);
  };
  const [configOpen, setConfigOpen] = useState(false);
  const [enabling, setEnabling] = useState(false);
  const [enableError, setEnableError] = useState<unknown>(null);
  const [syncing, setSyncing] = useState(false);
  const [syncError, setSyncError] = useState<unknown>(null);
  const [syncMessage, setSyncMessage] = useState<string | null>(null);

  const status = pricing.data ?? costs.data?.pricing ?? null;
  // 当日汇率：费用查询结果优先（含 cached/default/settings 回退），其次定价状态。
  const fxRate = costs.data?.fxRate ?? pricing.data?.fxRate ?? rate;
  const fxFallback =
    currency === "cny" && (costs.data?.fxFallback ?? pricing.data?.fxFallback ?? true);
  const table = costGroupsView(costs.data?.groups, expanded);

  // 费用图派生视图：只按图数据 + 币种重算，不触碰表格组织与排序。
  const trendData = trend.data;
  const isTotal = view === "total";
  const trendView = useMemo(
    () =>
      costSeriesView(
        trendData?.series,
        currency,
        feeExpanded,
        isTotal,
        trendData ?? undefined,
        t,
        isTotal ? "model" : view
      ),
    [trendData, currency, feeExpanded, isTotal, t, view]
  );
  const trendLayout = useMemo(
    () => buildCostTrendLayout(trendView, currency, feeExpanded),
    [trendView, currency, feeExpanded]
  );
  const hiddenGroups = Math.max(0, (trendData?.series.length ?? 0) - 5);

  const refreshAll = async () => {
    await Promise.all([pricing.refetch(), costs.refetch(), trend.refetch()]);
  };

  const handleEnablePricing = async () => {
    setEnabling(true);
    setEnableError(null);
    try {
      await usagePricingSetEnabled(true);
      await refreshAll();
    } catch (e) {
      setEnableError(e);
    } finally {
      setEnabling(false);
    }
  };

  /** 手动强制同步价格（2026-10-20 用户裁决）：联网刷新 models.dev + 人民币来源 + 当日汇率。 */
  const handleSyncPricing = async () => {
    setSyncing(true);
    setSyncError(null);
    setSyncMessage(null);
    try {
      const refreshed = await usagePricingRefresh();
      await refreshAll();
      if (refreshed.lastError) {
        setSyncError({ code: "usage-internal", detail: refreshed.lastError });
        return;
      }
      setSyncMessage(
        refreshed.fetchedAt === null
          ? t("usage.cost.syncDoneNoSnapshot")
          : t("usage.cost.syncDone", { time: fmtDateTime(refreshed.fetchedAt) })
      );
    } catch (e) {
      setSyncError(e);
    } finally {
      setSyncing(false);
    }
  };

  // 维度按钮与币种切换常驻（加载/错误态也在场，切维度不会把控件本身卸掉）。
  const toolbar = (
    <div className="flex flex-wrap items-center gap-3">
      <UsageDimensionButtons
        groupBy={view}
        onChange={handleGroupByChange}
        idPrefix="usage-cost-group"
        t={t}
        options={COST_VIEW_ORDER}
      />
      {/* 币种快捷切换：只换显示层；设置页汇率输入与 USD 导出保留不动 */}
      <div className="flex flex-wrap items-center gap-1.5">
        <span className="text-muted-foreground text-xs">{t("usage.costTable.currencyToggle")}</span>
        {(["usd", "cny"] as const).map((key) => (
          <Button
            key={key}
            size="sm"
            variant={currency === key ? "default" : "outline"}
            aria-pressed={currency === key}
            data-testid={`usage-cost-table-currency-${key}`}
            onClick={() => setCurrency(key)}
          >
            {key.toUpperCase()}
          </Button>
        ))}
      </div>
    </div>
  );

  // 图区独立三态 + 细分空态：与下表各自加载/失败/成功，互不影响。
  // 区分「关闭 / 无记录 / 无可用小时 / 全缺价 / 真实免费 0」：
  // 判「当前币种有没有已估金额」（复用 chart 单币种 hasData），免费窗 amount='0'
  // 保留可交互零桶；不再用另一币种的正额冒充当前币种有数据。
  const chartEmptyKey = !trendData
    ? "usage.cost.trend.loading"
    : trendData.state === "closed"
      ? "usage.cost.trend.closed"
      : trendData.noUsableHours
        ? "usage.cost.trend.noUsableHours"
        : trendData.buckets.every((b) => !b.total.hasSamples)
          ? "usage.cost.trend.noRecords"
          : !trendView.hasData
            ? "usage.cost.trend.allUnpriced"
            : "usage.cost.trend.empty";
  const chartEmptyNotes = trendData ? emptyStateNotes(trendData, t) : [];
  const chartSection = (
    <section aria-label={t("usage.cost.trend.title")} className="border-border border-b pb-3">
      <h3 className="text-sm font-medium">{t("usage.cost.trend.title")}</h3>
      {trend.isPending ? (
        <p data-testid="usage-cost-trend-loading" className="text-muted-foreground text-sm">
          {t("common.loading")}
        </p>
      ) : trend.isError ? (
        <div data-testid="usage-cost-trend-error" role="alert" className="space-y-2">
          <p className="text-destructive text-sm">{usageErrMsg(trend.error, t)}</p>
          <Button size="sm" variant="outline" onClick={() => void trend.refetch()}>
            {t("common.retry")}
          </Button>
        </div>
      ) : trendData && trendView.hasData ? (
        <UsageCostTrendChart
          view={trendView}
          layout={trendLayout}
          currency={currency}
          grouped={!isTotal}
          expanded={feeExpanded}
          hiddenCount={hiddenGroups}
          t={t}
          onToggleExpand={() => setFeeExpanded((v) => !v)}
        />
      ) : (
        <p data-testid="usage-cost-trend-empty" className="text-muted-foreground text-sm">
          {t(chartEmptyKey)}
          {chartEmptyNotes.map((note) => (
            <span key={note} className="mt-1 block text-[11px]">
              {note}
            </span>
          ))}
        </p>
      )}
    </section>
  );

  let body: ReactNode;
  if (costs.isPending) {
    body = (
      <p data-testid="usage-cost-loading" className="text-muted-foreground text-sm">
        {t("common.loading")}
      </p>
    );
  } else if (costs.isError) {
    body = (
      <div data-testid="usage-cost-error" role="alert" className="space-y-2">
        <p className="text-destructive text-sm">{usageErrMsg(costs.error, t)}</p>
        <Button size="sm" variant="outline" onClick={() => void costs.refetch()}>
          {t("common.retry")}
        </Button>
      </div>
    );
  } else {
    body = (
      <div data-testid="usage-cost-body" className="space-y-2">
        {status?.stale && status.snapshotId !== null ? (
          <p data-testid="usage-cost-stale" className="text-muted-foreground text-xs">
            {t("usage.cost.stale", {
              time: status.fetchedAt === null ? EM_DASH : fmtDateTime(status.fetchedAt),
            })}
          </p>
        ) : null}

        {status?.refreshing ? (
          <p data-testid="usage-cost-refreshing" className="text-muted-foreground text-xs">
            {t("usage.cost.refreshing")}
          </p>
        ) : null}

        {syncMessage ? (
          <p
            data-testid="usage-cost-sync-status"
            role="status"
            className="text-muted-foreground text-xs"
          >
            {syncMessage}
          </p>
        ) : null}
        {syncError ? (
          <p data-testid="usage-cost-sync-error" role="alert" className="text-destructive text-xs">
            {usageErrMsg(syncError, t)}
          </p>
        ) : null}

        {status !== null && status.snapshotId === null ? (
          <div
            data-testid="usage-cost-no-pricing"
            className="flex flex-wrap items-center gap-2 text-xs"
          >
            <span className="text-muted-foreground">
              {status.enabled ? t("usage.cost.noSnapshotYet") : t("usage.cost.noSnapshot")}
            </span>
            {!status.enabled ? (
              <Button
                size="sm"
                variant="outline"
                data-testid="usage-cost-enable-pricing"
                disabled={enabling}
                onClick={() => void handleEnablePricing()}
              >
                {t("usage.cost.enablePricing")}
              </Button>
            ) : null}
            {enableError ? (
              <span className="text-destructive">{usageErrMsg(enableError, t)}</span>
            ) : null}
          </div>
        ) : null}

        {currency === "cny" ? (
          <p
            data-testid="usage-cost-converted-legend"
            className="text-muted-foreground text-[11px]"
          >
            {t("usage.cost.convertedLegend")}
          </p>
        ) : null}

        {table.visible.length === 0 ? (
          <p data-testid="usage-cost-empty" className="text-muted-foreground text-sm">
            {t("usage.cost.empty")}
          </p>
        ) : (
          <GroupedCostTable t={t} groupBy={tableGroup} groups={table.visible} />
        )}

        {table.hiddenCount > 0 || expanded ? (
          <Button
            size="sm"
            variant="ghost"
            data-testid="usage-cost-more"
            aria-expanded={expanded}
            aria-controls="usage-cost-rows"
            onClick={() => setExpanded((v) => !v)}
          >
            {expanded ? t("usage.cost.less") : t("usage.cost.more", { n: table.hiddenCount })}
          </Button>
        ) : null}

        <p className="text-muted-foreground text-[11px]">{t("usage.cost.tokenBasis")}</p>
      </div>
    );
  }

  return (
    <>
      <UsageFold
        id="cost"
        title={t("usage.cost.title")}
        open={open}
        onOpenChange={onOpenChange}
        summary={
          <>
            <span data-testid="usage-cost-disclaimer">{t("usage.cost.disclaimer")}</span>
            <span data-testid="usage-cost-currency">
              {" · "}
              {currency === "cny"
                ? t("usage.cost.currencyHintCnyDaily", { rate: fxRate })
                : t("usage.cost.currencyHintUsd")}
              {fxFallback ? ` · ${t("usage.cost.currencyFallback")}` : null}
            </span>
          </>
        }
        actions={
          <>
            {status?.enabled ? (
              <Button
                size="sm"
                variant="outline"
                data-testid="usage-cost-sync"
                disabled={syncing || status.refreshing}
                onClick={() => void handleSyncPricing()}
              >
                <RefreshCw
                  className={
                    syncing || status.refreshing ? "h-3.5 w-3.5 animate-spin" : "h-3.5 w-3.5"
                  }
                  aria-hidden="true"
                />
                {t("usage.cost.sync")}
              </Button>
            ) : null}
            <Button
              size="sm"
              variant="outline"
              data-testid="usage-cost-manage"
              aria-haspopup="dialog"
              onClick={() => setConfigOpen(true)}
            >
              {t("usage.cost.manage")}
            </Button>
          </>
        }
      >
        <div className="space-y-2">
          {toolbar}
          {chartSection}
          {body}
        </div>
      </UsageFold>

      {/* 管理配置 → 与设置页共用的配置弹窗（模型条目 + 可折叠高级覆盖）。
          弹窗关闭时不挂载内容，observed entries / 覆盖价查询随之停发。 */}
      <UsageConfigDialog t={t} instanceId="cost" open={configOpen} onOpenChange={setConfigOpen} />
    </>
  );
}
