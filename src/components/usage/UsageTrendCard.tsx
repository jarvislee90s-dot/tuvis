// 趋势卡（V2 Task 12）——**始终返回 Card**：空态/不可用/错误只替换内容区，卡头与筛选器常在。
//
// 三条纪律不变：
//  ① 内层直接用 `TrendChartWithTooltip`（不复制几何、不另写 tooltip）；
//  ② `busy` 时**隐藏峰值与环比**（旧数字不是当前筛选口径的测量值）；没有图时优先加载态；
//  ③ 取色全在 `TrendChart` 内，本卡只用语义类，零硬编码色值。
//
// V2 新增：卡头 `filters` 插槽（局部工具/渠道筛选，不联动 A/C）；`unavailableHint` 展示
// `UsageTrend.available=false` 的原因；错误正文与重试也留在卡内（不影响其它分区）。
//
// 2026-12-09 四维改造（Task 4）：同文件新增 `GroupedUsageTrendCard`——消费
// `UsageGroupedTrend`，默认按模型 + 堆积；旧 `UsageTrendCard` 保持不变（固定分享 / 旧测试）。
import { useId, useState, type ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { Card, CardAction, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { GroupedUsageTrendChart } from "@/components/usage/GroupedUsageTrendChart";
import {
  TREND_VIEW_ORDER,
  UsageDimensionButtons,
  type UsageViewGroup,
} from "@/components/usage/UsageDimensionButtons";
import { TotalUsageTrendChart } from "@/components/usage/TotalUsageTrendChart";
import { TrendChartWithTooltip, type ChartPoint } from "@/components/usage/TrendChart";
import {
  bucketTip,
  buildGroupedTrendView,
  fmtSignedTokens,
  layoutGroupedTrend,
  type TrendMode,
} from "@/lib/usage/groupedTrend";
import { usageAgentLabel } from "@/lib/usage/format";
import { getLang } from "@/lib/usage/lang";
import { type TFn } from "@/lib/usage/range";
import type { UsageGroupedTrend } from "@/types/usageV2";

const CHART_W = 880;
const CHART_H = 112;

export interface UsageTrendCardProps {
  /** 趋势点（`trendPoints` 产物）；< 2 点画不出线 → 内容区空态 */
  points: ChartPoint[];
  /** 本窗口没量到 token → 内容区空态（不画贴底零线） */
  unmeasured: boolean;
  /** 右峰值文案；`busy` 时不显示 */
  peakLabel: string;
  /** 环比文案（空串 = 不渲染）；`busy` 时不显示 */
  compareLabel: string;
  title: string;
  loadingLabel: string;
  emptyLabel: string;
  busy: boolean;
  /** 卡头筛选插槽（V2 局部筛选器） */
  filters?: ReactNode;
  /** `UsageTrend.available=false` 的原因；有值时内容区显示它 */
  unavailableHint?: string | null;
  /** 查询失败正文（只替换内容区） */
  errorMessage?: string | null;
  retryLabel?: string;
  onRetry?: () => void;
}

export function UsageTrendCard({
  points,
  unmeasured,
  peakLabel,
  compareLabel,
  title,
  loadingLabel,
  emptyLabel,
  busy,
  filters,
  unavailableHint,
  errorMessage,
  retryLabel,
  onRetry,
}: UsageTrendCardProps) {
  const error = errorMessage ?? null;
  const unavailable = unavailableHint ?? null;
  const hasChart = !error && !unavailable && !unmeasured && points.length >= 2;
  const showStats = !busy && hasChart;

  let content: ReactNode;
  if (error) {
    content = (
      <div className="space-y-2">
        <p data-testid="usage-trend-error" className="text-destructive text-sm">
          {error}
        </p>
        {onRetry ? (
          <Button size="sm" variant="outline" onClick={onRetry}>
            {retryLabel}
          </Button>
        ) : null}
      </div>
    );
  } else if (unavailable) {
    content = (
      <p data-testid="usage-trend-unavailable" className="text-muted-foreground text-sm">
        {unavailable}
      </p>
    );
  } else if (unmeasured || points.length < 2) {
    content = busy ? (
      <p data-testid="usage-loading" className="text-muted-foreground text-sm">
        {loadingLabel}
      </p>
    ) : (
      <p data-testid="usage-empty" className="text-muted-foreground text-sm">
        {emptyLabel}
      </p>
    );
  } else {
    content = (
      <TrendChartWithTooltip
        points={points}
        width={CHART_W}
        height={CHART_H}
        idPrefix="usage-trend-card"
      />
    );
  }

  return (
    <Card data-testid="usage-trend-card" className="gap-3 py-4">
      <CardHeader className="gap-1 px-4">
        <CardTitle>{title}</CardTitle>
        <CardAction>
          <div className="flex flex-col items-end gap-1">
            {filters}
            <div className="flex flex-col items-end gap-0.5">
              {busy ? (
                <span className="text-muted-foreground text-xs">{loadingLabel}</span>
              ) : showStats ? (
                <span
                  className="text-muted-foreground text-xs whitespace-nowrap"
                  data-testid="usage-trend-peak"
                >
                  {peakLabel}
                </span>
              ) : null}
              {showStats && compareLabel ? (
                <span
                  className="text-muted-foreground text-xs whitespace-nowrap"
                  data-testid="usage-trend-compare"
                >
                  {compareLabel}
                </span>
              ) : null}
            </div>
          </div>
        </CardAction>
      </CardHeader>
      <CardContent className="px-4">{content}</CardContent>
    </Card>
  );
}

// ── 2026-12-09 Task 4：四维分组趋势卡 ─────────────────────────────────────

export interface GroupedUsageTrendCardProps {
  data: UsageGroupedTrend | null | undefined;
  /** `total` 是前端呈现视图（映射后端 model 分组数据），不是第五个 DistributionGroup。 */
  groupBy: UsageViewGroup;
  onGroupByChange(groupBy: UsageViewGroup): void;
  mode: TrendMode;
  onModeChange(mode: TrendMode): void;
  expanded: boolean;
  onExpandedChange(expanded: boolean): void;
  loading: boolean;
  busy: boolean;
  errorMessage?: string | null;
  retryLabel?: string;
  onRetry?: () => void;
  title: string;
  loadingLabel: string;
  emptyLabel: string;
  t: TFn;
}

/**
 * 四维分组趋势卡：默认按模型 + 堆积。
 *
 * 数据只来自 `data`（一次查询）；模式 / 展开 / 悬浮 / 语言都在前端派生，**不触发新查询**。
 * 摘要（区间合计 / 峰值 / 环比）始终按全量算，不随展开重算；峰值与环比在 busy 时隐藏。
 * 空态（无正量）与错误只替换内容区，卡头按钮常在。
 */
export function GroupedUsageTrendCard({
  data,
  groupBy,
  onGroupByChange,
  mode,
  onModeChange,
  expanded,
  onExpandedChange,
  loading,
  busy,
  errorMessage,
  retryLabel,
  onRetry,
  title,
  loadingLabel,
  emptyLabel,
  t,
}: GroupedUsageTrendCardProps) {
  const autoId = useId().replace(/[^a-zA-Z0-9_-]/g, "");
  const lang = getLang();
  const view = buildGroupedTrendView(data, t, usageAgentLabel);
  const isTotal = groupBy === "total";
  // 实测 ≠ 非零：后端新给的 `hasMeasuredTokens` 为 true 时，即使全窗净额相抵为 0
  // 也照画总线；false 明确「没量到」⇒ 空态。旧响应无此字段时沿用非零逻辑，保持向后兼容。
  const hasMeasured =
    typeof data?.hasMeasuredTokens === "boolean"
      ? data.hasMeasuredTokens
      : view.series.some((s) => s.values.some((v) => v !== 0));
  const showChart = hasMeasured && view.buckets.length > 0;
  const layout = !isTotal && showChart ? layoutGroupedTrend(view, mode, expanded) : null;
  // 桶身份 = 维度 + 粒度 + 桶键序列。身份**一变就清空选择**，包括 A→B→A 回到原键：
  // 旧下标不能因键序再次相等而复活；同一数据的模式切换 / 展开 / 刷新（键序不变）保留。
  // 用上一次渲染的 identity 在 render 期比对，避免 effect 滞后一帧显示旧桶。
  const tipIdentity = `${groupBy}|${view.granularity}|${view.buckets.map((b) => b.key).join(",")}`;
  const [active, setActive] = useState<{ index: number; identity: string } | null>(null);
  const [lastTipIdentity, setLastTipIdentity] = useState(tipIdentity);
  if (lastTipIdentity !== tipIdentity) {
    setLastTipIdentity(tipIdentity);
    setActive(null);
  }
  const error = errorMessage ?? null;

  const activeIndex =
    (layout || isTotal) &&
    active !== null &&
    active.identity === tipIdentity &&
    active.index >= 0 &&
    active.index < view.buckets.length
      ? active.index
      : null;
  const tip =
    (layout || isTotal) && activeIndex !== null
      ? bucketTip(view, activeIndex, expanded, t, lang)
      : null;
  // 峰值取实际桶净总量最大值，不把纯负峰值截成 0（与提示净值同口径）。
  const totalEdgePeak = view.buckets.length
    ? view.buckets.reduce(
        (peak, bucket) => Math.max(peak, bucket.totalTokens),
        view.buckets[0].totalTokens
      )
    : 0;
  const totalTokens = Number.isFinite(data?.totalTokens) ? (data?.totalTokens ?? 0) : 0;
  // 卡头第二行改为图表口径说明：不再显示旧环比，也不伪造不可比窗口的 0%。
  const showStats = !busy && !error && showChart;

  // 图例与绘图同口径：独立折叠只列前五（Other 只在提示里）；堆积折叠列前五 + 其他。
  // 全部视图只有总量线，不画图例与展开按钮。
  const legendSeries = isTotal
    ? []
    : expanded
      ? view.series
      : mode === "stacked" && view.other
        ? [...view.top, view.other]
        : view.top;

  let content: ReactNode;
  if (error) {
    content = (
      <div className="space-y-2" role="alert">
        <p data-testid="usage-trend-error" className="text-destructive text-sm">
          {error}
        </p>
        {onRetry ? (
          <Button size="sm" variant="outline" onClick={onRetry}>
            {retryLabel}
          </Button>
        ) : null}
      </div>
    );
  } else if (loading && !showChart) {
    content = (
      <p data-testid="usage-trend-loading" className="text-muted-foreground text-sm">
        {loadingLabel}
      </p>
    );
  } else if (!showChart || (!isTotal && !layout)) {
    content = (
      <p data-testid="usage-trend-empty" className="text-muted-foreground text-sm">
        {emptyLabel}
      </p>
    );
  } else if (isTotal) {
    content = (
      <TotalUsageTrendChart
        view={view}
        activeIndex={activeIndex}
        tipTotal={tip?.total ?? null}
        idPrefix={`total-trend-${autoId}`}
        lang={lang}
        t={t}
        onActivate={(index) => setActive({ index, identity: tipIdentity })}
        onClear={() => setActive(null)}
      />
    );
  } else if (layout) {
    content = (
      <GroupedUsageTrendChart
        view={view}
        layout={layout}
        mode={mode}
        expanded={expanded}
        activeIndex={activeIndex}
        tip={tip}
        idPrefix={`grouped-trend-${autoId}`}
        t={t}
        onActivate={(index) => setActive({ index, identity: tipIdentity })}
        onClear={() => setActive(null)}
      />
    );
  }

  return (
    <Card data-testid="usage-trend-card" className="gap-3 py-4">
      <CardHeader className="gap-1 px-4">
        <CardTitle>{title}</CardTitle>
        <CardAction>
          <div className="flex flex-col items-end gap-1">
            <div className="flex flex-col items-end gap-0.5 text-xs whitespace-nowrap">
              {showStats ? (
                <>
                  {/* 第一行：峰值 · 区间合计（全量净值，不随模式/展开改变）；
                      第二行：图表口径说明（不是旧环比、不重复 sr-only 数值）。 */}
                  <span
                    data-testid="usage-trend-summary"
                    className="text-muted-foreground tabular-nums"
                  >
                    <span data-testid="usage-trend-peak">
                      {t("usage.card.peak", { v: fmtSignedTokens(totalEdgePeak, lang) })}
                    </span>{" "}
                    ·{" "}
                    <span data-testid="usage-trend-total">
                      {t("usage.card.compareSubject")} {fmtSignedTokens(totalTokens, lang)}
                    </span>
                  </span>
                  <span data-testid="usage-trend-axis-note" className="text-muted-foreground">
                    {isTotal
                      ? t("usage.trend.descTotal")
                      : mode === "stacked"
                        ? t("usage.trend.descStacked")
                        : t("usage.trend.descSeparate")}
                  </span>
                </>
              ) : busy && !error ? (
                <span className="text-muted-foreground">{loadingLabel}</span>
              ) : null}
            </div>
          </div>
        </CardAction>
      </CardHeader>

      <CardContent className="space-y-2 px-4">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <UsageDimensionButtons
            groupBy={groupBy}
            onChange={onGroupByChange}
            idPrefix="usage-trend-group"
            options={TREND_VIEW_ORDER}
            t={t}
          />
          <div
            className="flex items-center gap-1.5"
            role="group"
            aria-label={t("usage.trend.modeGroup")}
          >
            <Button
              size="sm"
              variant={!isTotal && mode === "separate" ? "default" : "outline"}
              aria-pressed={!isTotal && mode === "separate"}
              aria-label={t("usage.trend.modeSeparate")}
              data-testid="usage-trend-mode-separate"
              disabled={isTotal}
              onClick={() => onModeChange("separate")}
            >
              {t("usage.trend.modeSeparate")}
            </Button>
            <Button
              size="sm"
              variant={!isTotal && mode === "stacked" ? "default" : "outline"}
              aria-pressed={!isTotal && mode === "stacked"}
              aria-label={t("usage.trend.modeStacked")}
              data-testid="usage-trend-mode-stacked"
              disabled={isTotal}
              onClick={() => onModeChange("stacked")}
            >
              {t("usage.trend.modeStacked")}
            </Button>
          </div>
        </div>

        {showChart && !isTotal ? (
          <div className="flex flex-wrap items-start gap-x-3 gap-y-1">
            <div
              data-testid="usage-trend-legend"
              className="text-muted-foreground flex min-w-0 flex-1 flex-wrap items-center gap-x-3 gap-y-1 text-xs"
            >
              {legendSeries.map((series) => (
                <span
                  key={series.key}
                  data-testid={`usage-trend-legend-${series.key}`}
                  className="inline-flex max-w-full min-w-0 items-center gap-1"
                >
                  {series.dash ? (
                    <i
                      aria-hidden="true"
                      data-dash={series.dash}
                      className="inline-block w-3 flex-none border-t-2"
                      style={{
                        borderColor: mode === "stacked" ? series.barColor : series.color,
                        borderTopStyle: "dashed",
                      }}
                    />
                  ) : (
                    <i
                      aria-hidden="true"
                      className="inline-block h-2 w-2 flex-none rounded-full"
                      style={{
                        backgroundColor: mode === "stacked" ? series.barColor : series.color,
                      }}
                    />
                  )}
                  <span
                    className="truncate"
                    title={
                      series.modelIds?.length
                        ? `${series.name} · ${series.modelIds.join(", ")}`
                        : series.name
                    }
                  >
                    {series.name}
                  </span>
                </span>
              ))}
            </div>
            {view.series.length > 5 ? (
              <Button
                size="sm"
                variant="ghost"
                data-testid="usage-trend-expand"
                aria-expanded={expanded}
                onClick={() => onExpandedChange(!expanded)}
              >
                {expanded
                  ? t("usage.trend.expandLess")
                  : t("usage.trend.expandMore", { n: view.series.length - 5 })}
              </Button>
            ) : null}
          </div>
        ) : null}

        {content}
      </CardContent>
    </Card>
  );
}
