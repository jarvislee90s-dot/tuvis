// API 等效费用趋势图（增量 Task 5）：纯 SVG、零测量；只消费费用适配纯层。
//
// 纪律：
//  * 柱高 = 当前币种已估价金额（后端定点金额投影），按等宽槽居中、实色细白分隔；
//    与 Token 柱同色序、同柱宽、同净额守恒，不画渐变/总量线/圆点；
//  * 折叠前五 + 灰「其他」；展开只拆其他为真实组，桶位/轴不跳变；
//  * 图按费用榜，表按 Token 榜，二者独立；缺价 null 不当 0，coverageRate=null
//    明说「覆盖率未知」，dailyFallback / 无可用小时 / 无法落桶在说明与提示如实申报；
//  * 键盘：SVG 可聚焦（Tab），左右/Home/End 选同桶，Escape 关闭并从提示退回图表；
//    指针与焦点各自记录，两者都离开才关提示。
import { useRef, useState, useEffect } from "react";
import { handleTrendBucketKey, useTrendChartWidth } from "@/components/usage/trendChartInteraction";
import type { TFn } from "@/lib/usage/range";
import type { DisplayCurrency } from "@/lib/usage/displayCurrency";
import {
  buildCostTrendColumns,
  costTooltip,
  costTrendDescription,
  type CostSeriesView,
  type CostTip,
  type CostTrendLayout,
} from "@/lib/usage/costTrend";
import { tooltipPlacement } from "@/lib/usage/groupedTrend";

export interface UsageCostTrendChartProps {
  view: CostSeriesView;
  layout: CostTrendLayout;
  currency: DisplayCurrency;
  /** 分组视图（渠道/模型）为 true；total 视图隐藏图例与展开 */
  grouped: boolean;
  expanded: boolean;
  /** 折叠组数（用于展开按钮文案） */
  hiddenCount: number;
  t: TFn;
  onToggleExpand?(): void;
}

const n2 = (v: number): number => Number(v.toFixed(2));

/**
 * 轴刻度：当前币种金额，动态精度——小额（< 阈值）按数量级保留有效位，
 * 不让 1e-15 正金额被截成 0（费用表格式不动，这是图表专用）。
 */
function axisText(value: number, peak: number): string {
  if (value === 0) return "0";
  if (value >= 1000) return value.toLocaleString("en-US", { maximumFractionDigits: 0 });
  const magnitude = Math.abs(peak) > 0 ? Math.floor(Math.log10(Math.abs(peak))) : 0;
  // 至少保留 6 位；峰值 < 0.01 时再多留 2 位，保证相邻 tick 不同。
  const digits = Math.max(2, Math.min(15, 6 - Math.min(0, magnitude) + (peak < 0.01 ? 2 : 0)));
  const rounded = Number(value.toFixed(digits));
  if (rounded === 0 && value > 0) return value.toExponential(1);
  return rounded.toString();
}

export function UsageCostTrendChart({
  view,
  layout,
  currency,
  grouped,
  expanded,
  hiddenCount,
  t,
  onToggleExpand,
}: UsageCostTrendChartProps) {
  const svgRef = useRef<SVGSVGElement | null>(null);
  const areaRef = useRef<HTMLDivElement | null>(null);
  const pointerInside = useRef(false);
  const focusInside = useRef(false);
  const suppressFocusActivate = useRef(false);
  const containerWidth = useTrendChartWidth(areaRef, layout.width);
  const [activeIndex, setActiveIndex] = useState<number | null>(null);
  // 身份（视图 + 粒度 + 桶键序列）变化即清旧选择：同键 total→billingProfile→model 也不沿用旧下标，
  // A→B→A 不复活；币种/展开不在签名内，同桶保留。
  const bucketIdentity = `${view.trend.view}|${view.trend.granularity}|${view.trend.buckets
    .map((b) => b.key)
    .join(",")}`;
  useEffect(() => {
    setActiveIndex(null);
  }, [bucketIdentity]);

  const bucketCount = view.trend.buckets.length;
  const columns = buildCostTrendColumns(layout, view, currency, expanded);
  const safeIndex =
    activeIndex !== null && activeIndex >= 0 && activeIndex < bucketCount ? activeIndex : null;
  const tip: CostTip | null =
    safeIndex === null ? null : costTooltip(view, safeIndex, expanded, currency, t);

  const anchorX = safeIndex === null ? 0 : (layout.x[safeIndex] / layout.width) * containerWidth;
  const placement = tooltipPlacement(anchorX, containerWidth);

  const clear = () => {
    setActiveIndex(null);
  };

  const handleKeyDown = (event: React.KeyboardEvent<SVGSVGElement>) =>
    handleTrendBucketKey(event, bucketCount, activeIndex, setActiveIndex, clear);

  const legendRows = view.grouped
    ? expanded
      ? view.ranked
      : [...view.top, ...(view.other ? [view.other] : [])]
    : [];
  const description = costTrendDescription(view, t);

  return (
    <div
      data-testid="usage-cost-trend"
      ref={areaRef}
      className="relative"
      style={{ minHeight: 1 }}
      onFocusCapture={() => {
        focusInside.current = true;
      }}
      onBlurCapture={(event) => {
        const next = event.relatedTarget;
        focusInside.current = next instanceof Node && event.currentTarget.contains(next);
        if (!focusInside.current && !pointerInside.current) clear();
      }}
      onPointerEnter={() => {
        pointerInside.current = true;
      }}
      onPointerLeave={(event) => {
        const related = event.relatedTarget;
        if (related instanceof Node && event.currentTarget.contains(related)) return;
        pointerInside.current = false;
        if (!focusInside.current) clear();
      }}
    >
      {/* 卡头第二行：当前币种 + 柱高含义 + 降级/缺口申报 */}
      <p data-testid="usage-cost-trend-desc" className="text-muted-foreground text-[11px]">
        {description}
      </p>

      {grouped ? (
        <div
          data-testid="usage-cost-trend-legend"
          className="text-muted-foreground flex flex-wrap items-center gap-x-3 gap-y-1 pt-1 text-[11px]"
          aria-label={t("usage.cost.trend.legendAria")}
        >
          {legendRows.map((row) => (
            <span key={row.key} className="inline-flex min-w-0 items-center gap-1.5">
              <i
                aria-hidden="true"
                className="inline-block h-2 w-2 flex-none rounded-full"
                style={{ backgroundColor: row.color }}
              />
              <span className="min-w-0 [overflow-wrap:anywhere]">
                {row.isOther ? t("usage.trend.other") : row.displayName}
              </span>
            </span>
          ))}
        </div>
      ) : null}

      <svg
        ref={svgRef}
        data-testid="usage-cost-trend-svg"
        role="img"
        tabIndex={0}
        aria-label={t("usage.cost.trend.chartAria")}
        viewBox={`0 0 ${layout.width} ${layout.height}`}
        className="text-muted-foreground focus-visible:outline-ring block h-auto w-full touch-pan-y overflow-visible focus-visible:outline-2 focus-visible:outline-offset-2"
        onFocus={() => {
          if (suppressFocusActivate.current) {
            suppressFocusActivate.current = false;
            return;
          }
          if (safeIndex === null && bucketCount > 0) setActiveIndex(0);
        }}
        onKeyDown={handleKeyDown}
      >
        {layout.axis.values.map((value) => (
          <g key={value}>
            <line
              data-testid="usage-cost-trend-grid"
              x1={layout.innerLeft}
              x2={layout.innerRight}
              y1={layout.y(value)}
              y2={layout.y(value)}
              stroke="var(--usage-track)"
            />
            <text
              x={layout.innerLeft - 8}
              y={layout.y(value) + 3}
              textAnchor="end"
              fontSize={10}
              fill="currentColor"
            >
              {axisText(value, layout.axis.max)}
            </text>
          </g>
        ))}

        {columns.flatMap((column, bucketIndex) =>
          column.segments.flatMap((segment) => [
            <rect
              key={`bar-${bucketIndex}-${segment.key}-${segment.direction}`}
              data-testid="usage-cost-trend-bar"
              data-series={segment.key}
              data-other={segment.isOther ? "true" : undefined}
              x={column.left}
              y={Math.min(segment.yStart, segment.yEnd)}
              width={column.width}
              height={Math.max(0, segment.height)}
              fill={segment.color}
            />,
            segment.separatorY === null ? null : (
              <path
                key={`sep-${bucketIndex}-${segment.key}-${segment.direction}`}
                data-testid="usage-cost-trend-bar-separator"
                d={`M ${column.left} ${n2(segment.separatorY)} h ${n2(column.width)}`}
                stroke="white"
                strokeWidth={0.8}
                strokeOpacity={0.92}
                fill="none"
              />
            ),
          ])
        )}

        {safeIndex !== null ? (
          <g pointerEvents="none">
            <rect
              data-testid="usage-cost-trend-cursor"
              x={layout.x[safeIndex] - layout.barWidth / 2}
              y={layout.innerTop}
              width={layout.barWidth}
              height={layout.innerBottom - layout.innerTop}
              fill="var(--primary)"
              opacity={0.07}
            />
          </g>
        ) : null}

        {layout.labelIndexes.map((index) => (
          <text
            key={view.trend.buckets[index]?.key ?? index}
            data-testid="usage-cost-trend-label"
            x={layout.x[index]}
            y={layout.height - 4}
            textAnchor="middle"
            fontSize={9}
            fill="currentColor"
          >
            {view.trend.buckets[index]?.label ?? ""}
          </text>
        ))}

        {layout.x.map((_x, index) => {
          const slot = bucketCount > 0 ? (layout.innerRight - layout.innerLeft) / bucketCount : 0;
          const left = layout.innerLeft + index * slot;
          return (
            <rect
              key={`hit-${view.trend.buckets[index]?.key ?? index}`}
              data-testid="usage-cost-trend-hit"
              data-index={index}
              x={left}
              y={layout.innerTop}
              width={Math.max(0, slot)}
              height={layout.innerBottom - layout.innerTop}
              fill="none"
              pointerEvents="all"
              onPointerEnter={() => setActiveIndex(index)}
              onClick={() => setActiveIndex(index)}
            />
          );
        })}
      </svg>

      {grouped && hiddenCount > 0 ? (
        <button
          type="button"
          data-testid="usage-cost-trend-expand"
          aria-expanded={expanded}
          className="text-muted-foreground hover:bg-accent rounded-md px-1.5 py-0.5 text-[11px]"
          onClick={onToggleExpand}
        >
          {expanded ? t("usage.trend.expandLess") : t("usage.trend.expandMore", { n: hiddenCount })}
        </button>
      ) : null}

      {tip ? (
        <div
          role="status"
          tabIndex={0}
          data-testid="usage-cost-trend-tooltip"
          onKeyDown={(event) => {
            if (event.key === "Escape") {
              event.preventDefault();
              clear();
              suppressFocusActivate.current = true;
              svgRef.current?.focus();
            }
          }}
          className="bg-popover text-popover-foreground border-border absolute top-1 z-10 max-h-[min(16rem,60vh)] overflow-y-auto overscroll-contain rounded-md border px-2.5 py-2 text-xs shadow-md"
          style={{
            left: placement.left,
            transform: `translateX(${placement.translateX}%)`,
            maxWidth: placement.width,
            width: "max-content",
          }}
        >
          <div className="flex items-baseline justify-between gap-3 pb-1 font-semibold">
            <span className="break-words">{tip.fullLabel}</span>
            <span className="whitespace-nowrap tabular-nums">
              {t("usage.cost.trend.tipTotal", { v: tip.total })}
            </span>
          </div>
          {/* 桶级本币元数据：无分组行（全部视图）或空桶仍保留本币状态/覆盖/换算，
              不重复标题金额、不含窗口总额与裸 i18n 键。 */}
          {tip.meta ? (
            <div
              data-testid="usage-cost-trend-tip-meta"
              className="text-muted-foreground pb-1 text-[11px] [overflow-wrap:anywhere]"
            >
              {tip.meta.status} · {tip.meta.coverageText}
              {tip.meta.converted ? ` · ${t("usage.cost.convertedPriceHint")}` : ""}
            </div>
          ) : null}
          {tip.rows.map((row) => (
            <div
              key={row.key}
              data-series={row.key}
              className="flex items-baseline justify-between gap-3 py-0.5"
            >
              <span className="inline-flex min-w-0 items-center gap-1.5">
                <i
                  aria-hidden="true"
                  className="inline-block h-2 w-2 flex-none rounded-full"
                  style={{ backgroundColor: row.color }}
                />
                <span className="min-w-0 [overflow-wrap:anywhere]">{row.label}</span>
              </span>
              <span className="min-w-0 pl-1 text-right tabular-nums">
                {/* 只有金额 nowrap；状态/覆盖/换算可换行，窄英文框不挤长文案。 */}
                <span className="block whitespace-nowrap">{row.amount}</span>
                <span className="text-muted-foreground block text-[11px] [overflow-wrap:anywhere]">
                  {row.status} · {row.coverageText}
                  {row.converted ? ` · ${t("usage.cost.convertedPriceHint")}` : ""}
                </span>
                {row.fullEvidence ? (
                  <span className="text-muted-foreground block text-[11px] [overflow-wrap:anywhere]">
                    {row.fullEvidence}
                  </span>
                ) : null}
              </span>
            </div>
          ))}
          {tip.noteTexts.map((text, i) => (
            <p
              key={tip.noteKeys[i] ?? i}
              data-testid="usage-cost-trend-tip-note"
              className="text-muted-foreground pt-1 text-[11px]"
            >
              {text}
            </p>
          ))}
        </div>
      ) : null}
    </div>
  );
}
