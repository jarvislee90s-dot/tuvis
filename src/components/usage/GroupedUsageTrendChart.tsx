// 四维分组趋势绘图（Task 1 图形改造）：纯 SVG、零测量，几何全部来自纯函数。
//
// 纪律：
//  * 堆积展示：每桶一根实色柱，正负从零轴分向堆积，段间细白分隔；无渐变、无总量线、无每桶圆点。
//  * 独立展示：只画可见系列折线（取深线色），不画总上沿（摘要仍由卡片显示全量总量）。
//  * 色对来自 `trendGeometry.ts`：折线深、柱面亮；取色只认 `--usage-series-*` 主题变量。
//  * 键盘：SVG 可聚焦（Tab），左右方向键 / Home / End 切换同一桶提示，Escape 关闭。
import { useRef } from "react";
import { handleTrendBucketKey, useTrendChartWidth } from "@/components/usage/trendChartInteraction";
import { getLang } from "@/lib/usage/lang";
import type { TFn } from "@/lib/usage/range";
import {
  barSeriesOf,
  bucketTip,
  buildGroupedTrendView,
  fmtSignedTokens,
  tipValue,
  tooltipPlacement,
  type GroupedTrendLayout,
  type TrendMode,
} from "@/lib/usage/groupedTrend";
import { barWidthOf, buildBarColumns } from "@/lib/usage/trendGeometry";

export interface GroupedUsageTrendChartProps {
  view: ReturnType<typeof buildGroupedTrendView>;
  layout: GroupedTrendLayout;
  mode: TrendMode;
  expanded: boolean;
  activeIndex: number | null;
  tip: ReturnType<typeof bucketTip> | null;
  idPrefix: string;
  t: TFn;
  onActivate(index: number): void;
  onClear(): void;
}

const n2 = (value: number): number => Number(value.toFixed(2));

export function GroupedUsageTrendChart({
  view,
  layout,
  mode,
  expanded,
  activeIndex,
  tip,
  idPrefix,
  t,
  onActivate,
  onClear,
}: GroupedUsageTrendChartProps) {
  const lang = getLang();
  // idPrefix 仍由调用方传入（旧 API 兼容）；渐变已移除，仅作为 DOM 标识保留。
  void idPrefix;
  const n = view.buckets.length;
  // Escape 从已聚焦提示退回图表：清除后把焦点还给 SVG，但**不立刻重开**提示。
  const svgRef = useRef<SVGSVGElement | null>(null);
  const areaRef = useRef<HTMLDivElement | null>(null);
  // 焦点与指针是两套独立生命周期：两者都离开整体区域才关闭提示。
  //  - pointerInside：指针在绘图区域（含提示）内；
  //  - focusInside：焦点在绘图区域（图表或提示）内；
  //  - pointerDismissed：指针离开触发的关闭也会让「已无焦点」状态不再重开。
  const pointerInside = useRef(false);
  const focusInside = useRef(false);
  const suppressFocusActivate = useRef(false);
  // 真实容器宽度（用于提示横向翻边/夹紧）；jsdom 量不到时回退 viewBox 宽度。
  const containerWidth = useTrendChartWidth(areaRef, layout.width);

  const innerLeft = 58;
  const innerRight = layout.width - 20;
  // 等宽槽：n 桶把绘图区分成 n 个槽，中心 = 槽中（与布局 xOf 同口径）。
  const slot = (innerRight - innerLeft) / Math.max(1, n);
  // 提示是左翻（右缘对齐锚点）还是右翻，先按首选 320 决定；实测宽度更窄时
  // maxWidth 仍是 320，但右缘由 translateX 对齐，不会按 320 留出空白。
  const anchorX =
    activeIndex === null ? 0 : (layout.x[activeIndex] / layout.width) * containerWidth;
  const placement = tooltipPlacement(anchorX, containerWidth);

  // 堆积柱：从共用柱基元算逐桶段（正上负下、细白分隔、净额守恒）。
  // 独立模式仍走折线，不画柱。
  const spacing = slot;
  // 等宽槽下首末中心到边界恰好半槽，柱半宽 ≤ 半槽 ⇒ 首末柱不越界。
  const barWidth = barWidthOf(spacing, n, { left: spacing / 2, right: spacing / 2 });
  const columns =
    mode === "stacked" && n > 0
      ? buildBarColumns({
          series: barSeriesOf(view, mode, expanded),
          bucketCount: n,
          x: layout.x,
          width: barWidth,
          y: layout.y,
        })
      : [];

  const handleKeyDown = (event: React.KeyboardEvent<SVGSVGElement>) =>
    handleTrendBucketKey(event, n, activeIndex, onActivate, onClear);

  return (
    <div
      ref={areaRef}
      className="relative"
      style={{ minHeight: 1 }}
      onFocusCapture={() => {
        focusInside.current = true;
      }}
      onBlurCapture={(event) => {
        // 焦点移出整个区域才释放；relatedTarget 可能是 Window（出 WebView）或 null，
        // 只有 Node 才做 contains（Window 不是 Node，强行当 Node 会抛异常）。
        const next = event.relatedTarget;
        focusInside.current = next instanceof Node && event.currentTarget.contains(next);
        // 焦点是最后离开者时立即收起，不要求再补一次 pointerleave。
        if (!focusInside.current && !pointerInside.current) onClear();
      }}
      onPointerEnter={() => {
        pointerInside.current = true;
      }}
      onPointerLeave={(event) => {
        // 从图表移入提示（区域内的子节点）不算离开。
        const related = event.relatedTarget;
        if (related instanceof Node && event.currentTarget.contains(related)) return;
        // relatedTarget 为 Window（指针出 WebView）或 null：安全按「离开」处理。
        pointerInside.current = false;
        // 指针与焦点独立记录：只有最后一个也离开时才关闭提示。
        if (!focusInside.current) onClear();
      }}
    >
      <svg
        ref={svgRef}
        data-testid="usage-trend-svg"
        role="img"
        tabIndex={0}
        aria-label={t("usage.trend.chartAria")}
        viewBox={`0 0 ${layout.width} ${layout.height}`}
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
        {layout.axis.values.map((value) => (
          <g key={value}>
            <line
              data-testid="usage-trend-grid"
              x1={innerLeft}
              x2={innerRight}
              y1={layout.y(value)}
              y2={layout.y(value)}
              stroke="var(--usage-track)"
            />
            <text
              x={innerLeft - 8}
              y={layout.y(value) + 3}
              textAnchor="end"
              fontSize={10}
              fill="currentColor"
            >
              {fmtSignedTokens(value, lang)}
            </text>
          </g>
        ))}

        {/* 堆积展示：每桶一根实色柱，正段向上、负段向下；段间细白分隔；不画渐变/总量线/圆点。 */}
        {mode === "stacked"
          ? columns.flatMap((column, bucketIndex) =>
              column.segments.flatMap((segment) => [
                <rect
                  key={`bar-${bucketIndex}-${segment.key}-${segment.direction}`}
                  data-testid="usage-trend-bar"
                  data-series={segment.key}
                  data-direction={segment.direction === 1 ? "up" : "down"}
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
                    data-testid="usage-trend-bar-separator"
                    d={`M ${column.left} ${n2(segment.separatorY)} h ${n2(column.width)}`}
                    stroke="white"
                    strokeWidth={0.8}
                    strokeOpacity={0.92}
                    fill="none"
                  />
                ),
              ])
            )
          : null}

        {/* 独立展示：只画可见系列折线，折叠 Other 不画且不抬轴。 */}
        {mode !== "stacked"
          ? layout.layers.map((layer) => (
              <path
                key={`line-${layer.key}`}
                data-testid="usage-trend-line"
                data-series={layer.key}
                data-visible={expanded ? "true" : "false"}
                d={layer.linePath}
                fill="none"
                stroke={layer.color}
                strokeWidth={1.8}
                strokeDasharray={layer.dash ?? undefined}
                strokeLinecap="round"
                strokeLinejoin="round"
                vectorEffect="non-scaling-stroke"
              />
            ))
          : null}

        {/* 独立单桶/多桶：无焦点也有静态点，位置为折线上缘（悬浮时由光标组接管）。 */}
        {mode !== "stacked"
          ? layout.layers.flatMap((layer) =>
              layer.values.map((value, index) =>
                value !== 0 && index !== activeIndex ? (
                  <circle
                    key={`mark-${layer.key}-${index}`}
                    data-testid="usage-trend-mark"
                    data-series={layer.key}
                    cx={layout.x[index]}
                    cy={layout.y(layer.upper[index])}
                    r={2}
                    fill={layer.color}
                    stroke="var(--background)"
                    strokeWidth={0.5}
                  />
                ) : null
              )
            )
          : null}

        {activeIndex !== null ? (
          <g pointerEvents="none">
            <line
              data-testid="usage-trend-cursor"
              x1={layout.x[activeIndex]}
              x2={layout.x[activeIndex]}
              y1={10}
              y2={layout.baseY}
              stroke="currentColor"
              strokeOpacity={0.4}
              strokeDasharray="3 3"
            />
            {/* 光标定位点：堆积取柱顶/柱底，独立取折线上缘（与提示同一桶）。 */}
            {mode === "stacked"
              ? columns[activeIndex]?.segments.map((segment) => (
                  <circle
                    key={`dot-bar-${segment.key}-${segment.direction}`}
                    cx={layout.x[activeIndex]}
                    cy={segment.yEnd}
                    r={2.5}
                    fill={segment.color}
                    stroke="var(--background)"
                    strokeWidth={0.75}
                  />
                ))
              : layout.layers.map((layer) => (
                  <circle
                    key={`dot-${layer.key}`}
                    cx={layout.x[activeIndex]}
                    cy={layout.y(layer.upper[activeIndex])}
                    r={3}
                    fill={layer.color}
                    stroke="var(--background)"
                    strokeWidth={0.75}
                  />
                ))}
          </g>
        ) : null}

        {layout.labelIndexes.map((index) => (
          <text
            key={view.buckets[index].key}
            data-testid="usage-trend-label"
            x={layout.x[index]}
            y={layout.height - 4}
            textAnchor="middle"
            fontSize={9}
            fill="currentColor"
          >
            {view.buckets[index].label}
          </text>
        ))}

        {layout.x.map((_x, index) => {
          // 等宽槽：命中区左缘 = innerLeft + index*slot，右缘 = 左缘 + slot。
          const left = innerLeft + index * slot;
          const right = left + slot;
          return (
            <rect
              key={`hit-${view.buckets[index].key}`}
              data-testid="usage-trend-hit"
              data-index={index}
              x={left}
              y={10}
              width={Math.max(0, right - left)}
              height={layout.baseY - 10}
              fill="none"
              pointerEvents="all"
              onPointerEnter={() => onActivate(index)}
              onClick={() => onActivate(index)}
            />
          );
        })}
      </svg>

      {tip ? (
        <div
          role="status"
          tabIndex={0}
          data-testid="usage-trend-tooltip"
          onKeyDown={(event) => {
            if (event.key === "Escape") {
              event.preventDefault();
              onClear();
              // 焦点退回图表但不立刻重开提示（下一次显式聚焦/按键才恢复）。
              suppressFocusActivate.current = true;
              svgRef.current?.focus();
            }
          }}
          className="bg-popover text-popover-foreground border-border absolute top-1 z-10 max-h-[min(16rem,60vh)] overflow-y-auto overscroll-contain rounded-md border px-2.5 py-2 text-xs shadow-md"
          style={{
            // 左翻时以右缘对齐锚点（translateX(-100%)），实际宽度更窄也不会多留间隙；
            // maxWidth 只负责收窄，不参与间隙计算。
            left: placement.left,
            transform: `translateX(${placement.translateX}%)`,
            maxWidth: placement.width,
            width: "max-content",
          }}
        >
          <div className="flex items-baseline justify-between gap-3 pb-1 font-semibold">
            <span className="break-words">{tip.fullLabel}</span>
            <span className="whitespace-nowrap tabular-nums">
              {t("usage.trend.tipTotal", { v: tipValue(tip.total, lang) })}
            </span>
          </div>
          {tip.rows.map((row) => (
            <div
              key={row.key}
              data-series={row.key}
              data-net={row.value}
              data-components={
                row.components ? `${row.components.positive}/${row.components.negative}` : undefined
              }
              className="flex items-baseline justify-between gap-3 py-0.5"
            >
              <span className="inline-flex min-w-0 items-center gap-1.5">
                <i
                  aria-hidden="true"
                  className="inline-block h-2 w-2 flex-none rounded-full"
                  style={{ backgroundColor: mode === "stacked" ? row.barColor : row.color }}
                />
                <span className="min-w-0 [overflow-wrap:anywhere]">{row.label}</span>
              </span>
              <span className="shrink-0 pl-1 whitespace-nowrap tabular-nums">
                {/* 主读数恒为带符号净额（含相抵为 0）；分量只作副行，不替代主读数。 */}
                <span data-testid="usage-trend-tip-net">{tipValue(row.value, lang)}</span>
                {row.components ? (
                  <span
                    data-testid="usage-trend-tip-components"
                    className="text-muted-foreground ml-1 text-[10px]"
                  >
                    ({tipValue(row.components.positive, lang)} /{" "}
                    {tipValue(row.components.negative, lang)})
                  </span>
                ) : null}
              </span>
            </div>
          ))}
          {/* 负柱说明：柱显分量几何、提示读净总量，避免把柱高当净值。 */}
          {columns[activeIndex ?? 0]?.negativeBottom !== undefined &&
          (columns[activeIndex ?? 0]?.negativeBottom ?? 0) < 0 ? (
            <p
              data-testid="usage-trend-tip-negative-note"
              className="text-muted-foreground pt-1 text-[11px]"
            >
              {t("usage.trend.tipNegativeNote")}
            </p>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
