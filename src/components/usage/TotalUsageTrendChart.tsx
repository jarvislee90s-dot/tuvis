// 「全部」视图单线趋势图（Task 2）：独立于分组柱图，颜色与几何按
// `main@15e73d50` 的 TrendChart 外观（蓝线 + 圆点 + 蓝紫淡填充 + Token Y 轴）。
//
// 纪律：
//  * 数据只用当前分组响应 `buckets[].totalTokens`（净总量），不拼四次查询、不引旧单线 IPC；
//  * 纯 SVG、零测量：仅复用 `groupedTrend.ts` 的只读纯函数（轴 / 桶键 / 曲线 / 标签抽稀），
//    不修改 Task 1 的分组图或几何层；
//  * 交互与 `GroupedUsageTrendChart` 同口径：Tab 聚焦、左右/Home/End 选桶、Escape 退焦，
//    指针与焦点都离开才关提示，提示只显示总量、不列任何分组行。
import { getLang, type Lang } from "@/lib/usage/lang";
import { useRef } from "react";
import { handleTrendBucketKey, useTrendChartWidth } from "@/components/usage/trendChartInteraction";
import type { TFn } from "@/lib/usage/range";
import {
  GROUPED_PAD,
  axisFor,
  bucketTotals,
  fmtSignedTokens,
  fullBucketLabel,
  labelIndexesOf,
  smoothPath,
  tooltipPlacement,
  type GroupedTrendView,
} from "@/lib/usage/groupedTrend";

export interface TotalUsageTrendChartProps {
  view: GroupedTrendView;
  activeIndex: number | null;
  tipTotal: number | null;
  idPrefix: string;
  /** 当前界面语言（`fmtTokens` 的万/亿缩写口径）。 */
  lang: Lang;
  t: TFn;
  onActivate(index: number): void;
  onClear(): void;
}

const n2 = (value: number): number => Number(value.toFixed(2));

/** 全部视图：单蓝线 + 圆点 + 蓝紫渐淡填充，Token Y 刻度，桶提示仅总量。 */
export function TotalUsageTrendChart({
  view,
  activeIndex,
  tipTotal,
  idPrefix,
  lang = getLang(),
  t,
  onActivate,
  onClear,
}: TotalUsageTrendChartProps) {
  const n = view.buckets.length;
  const width = 880;
  const height = 200;
  const totals = bucketTotals(view);
  const axis = axisFor(totals);
  // 小量程 Token 轴步长至少 1：轴函数按数据量级可给出小数刻度，本图只画整 Token 刻度。
  if (axis.step < 1) {
    axis.step = 1;
    axis.values = Array.from(
      { length: Math.floor(axis.max) - Math.ceil(axis.min) + 1 },
      (_, i) => Math.ceil(axis.min) + i
    );
  }
  const innerLeft = GROUPED_PAD.l;
  const innerRight = width - GROUPED_PAD.r;
  const top = GROUPED_PAD.t;
  const baseY = height - GROUPED_PAD.b;
  const span = axis.max - axis.min;
  const y = (value: number): number =>
    top + (span > 0 ? (baseY - top) * (1 - (value - axis.min) / span) : baseY - top);
  const slot = n > 1 ? (innerRight - innerLeft) / (n - 1) : innerRight - innerLeft;
  const x = Array.from({ length: n }, (_, index) =>
    n <= 1 ? innerLeft + (innerRight - innerLeft) / 2 : innerLeft + slot * index
  );
  const points = x.map((cx, index) => ({ x: cx, y: y(totals[index]) }));
  const line = smoothPath(points);
  // 淡填充闭合到真实零轴 y(0)：全负时零轴在绘图区顶部，不能落到绘图区底边伪造正量填充。
  const zeroY = y(0);
  const area = `${line} L ${n2(x[n - 1] ?? innerLeft)} ${n2(zeroY)} L ${n2(x[0] ?? innerLeft)} ${n2(zeroY)} Z`;
  const gradientId = `${idPrefix.replace(/[^a-zA-Z0-9_-]/g, "") || "total-trend"}-fill`;
  const svgRef = useRef<SVGSVGElement | null>(null);
  const suppressFocusActivate = useRef(false);
  const areaRef = useRef<HTMLDivElement | null>(null);
  const pointerInside = useRef(false);
  const focusInside = useRef(false);
  // 提示翻边/夹紧按容器实宽（窄窗）：jsdom 量不到时回退 viewBox 宽度。
  const containerWidth = useTrendChartWidth(areaRef, width);

  const handleKeyDown = (event: React.KeyboardEvent<SVGSVGElement>) =>
    handleTrendBucketKey(event, n, activeIndex, onActivate, onClear);

  const anchorX = activeIndex === null ? 0 : (x[activeIndex] / width) * containerWidth;
  const placement = tooltipPlacement(anchorX, containerWidth);
  const tip =
    activeIndex !== null && tipTotal !== null && view.buckets[activeIndex] ? (
      <div
        role="status"
        tabIndex={0}
        data-testid="usage-trend-tooltip"
        onKeyDown={(event) => {
          if (event.key === "Escape") {
            event.preventDefault();
            onClear();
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
          <span className="break-words">
            {fullBucketLabel(view.buckets[activeIndex].key, view.granularity)}
          </span>
          <span className="whitespace-nowrap tabular-nums">
            {t("usage.trend.tipTotal", { v: fmtSignedTokens(tipTotal, lang) })}
          </span>
        </div>
      </div>
    ) : null;

  return (
    <div
      ref={areaRef}
      className="relative"
      style={{ minHeight: 1 }}
      onFocusCapture={() => {
        focusInside.current = true;
      }}
      onBlurCapture={(event) => {
        const next = event.relatedTarget;
        focusInside.current = next instanceof Node && event.currentTarget.contains(next);
        if (!focusInside.current && !pointerInside.current) onClear();
      }}
      onPointerEnter={() => {
        pointerInside.current = true;
      }}
      onPointerLeave={(event) => {
        const related = event.relatedTarget;
        if (related instanceof Node && event.currentTarget.contains(related)) return;
        pointerInside.current = false;
        if (!focusInside.current) onClear();
      }}
    >
      <svg
        ref={svgRef}
        data-testid="usage-trend-svg"
        role="img"
        tabIndex={0}
        aria-label={t("usage.trend.chartAria")}
        viewBox={`0 0 ${width} ${height}`}
        className="text-muted-foreground focus-visible:outline-ring block h-auto w-full touch-pan-y overflow-visible focus-visible:outline-2 focus-visible:outline-offset-2"
        onFocus={() => {
          if (suppressFocusActivate.current) {
            suppressFocusActivate.current = false;
            return;
          }
          if (activeIndex === null) onActivate(0);
        }}
        onKeyDown={handleKeyDown}
      >
        <defs>
          {/* 唯一渐变例外：原生淡填充（蓝 → 紫，与旧 TrendChart 同口径）。 */}
          <linearGradient id={gradientId} x1="0" y1="0" x2="0" y2="1">
            <stop offset="0%" stopColor="var(--usage-accent-a)" stopOpacity={0.35} />
            <stop offset="100%" stopColor="var(--usage-accent-b)" stopOpacity={0.04} />
          </linearGradient>
        </defs>
        {axis.values.map((value) => (
          <g key={value}>
            <line
              data-testid="usage-trend-grid"
              x1={innerLeft}
              x2={innerRight}
              y1={y(value)}
              y2={y(value)}
              stroke="var(--usage-track)"
            />
            <text
              data-testid="usage-trend-axis-value"
              x={innerLeft - 8}
              y={y(value) + 3}
              textAnchor="end"
              fontSize={10}
              fill="currentColor"
            >
              {fmtSignedTokens(value, lang)}
            </text>
          </g>
        ))}
        <path data-testid="usage-trend-area" d={area} fill={`url(#${gradientId})`} stroke="none" />
        <path
          data-testid="usage-trend-line"
          d={line}
          fill="none"
          stroke="var(--usage-accent-a)"
          strokeWidth={1.5}
          strokeLinecap="round"
          strokeLinejoin="round"
        />
        {points.map((point, index) => (
          <circle
            key={view.buckets[index].key}
            data-testid="usage-trend-dot"
            cx={point.x}
            cy={point.y}
            r={2.5}
            fill="var(--usage-accent-a)"
          />
        ))}
        {activeIndex !== null ? (
          <g pointerEvents="none">
            <line
              data-testid="usage-trend-cursor"
              x1={x[activeIndex]}
              x2={x[activeIndex]}
              y1={top}
              y2={baseY}
              stroke="currentColor"
              strokeOpacity={0.4}
              strokeDasharray="3 3"
            />
            <circle
              data-testid="usage-trend-active-dot"
              cx={x[activeIndex]}
              cy={y(totals[activeIndex])}
              r={4}
              fill="var(--usage-accent-a)"
              stroke="var(--background)"
            />
          </g>
        ) : null}
        {labelIndexesOf(n).map((index) => (
          <text
            key={view.buckets[index].key}
            data-testid="usage-trend-label"
            x={x[index]}
            y={height - 4}
            textAnchor="middle"
            fontSize={9}
            fill="currentColor"
          >
            {view.buckets[index].label}
          </text>
        ))}
        {x.map((cx, index) => {
          const left = index === 0 ? innerLeft : cx - slot / 2;
          const right = index === n - 1 ? innerRight : cx + slot / 2;
          return (
            <rect
              key={`hit-total-${view.buckets[index].key}`}
              data-testid="usage-trend-hit"
              data-index={index}
              x={left}
              y={top}
              width={Math.max(0, right - left)}
              height={baseY - top}
              fill="none"
              pointerEvents="all"
              onPointerEnter={() => onActivate(index)}
              onClick={() => onActivate(index)}
            />
          );
        })}
      </svg>
      {tip}
    </div>
  );
}
