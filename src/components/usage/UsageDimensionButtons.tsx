// 共享四维按钮（Task 4 建立，Task 5 三卡复用）：模型 → 工具 → 渠道 → 项目。
//
// 纪律：
//  * 顺序固定（`DIMENSION_ORDER`），三卡选项与选中状态各自独立（受控组件，状态在页面顶层）；
//  * 2026-12-09 Task 2：可显式传 `options` 追加「全部」（趋势卡五维，全部最右）；
//    不传时保持原四维顺序，分布/费用卡与旧调用完全向后兼容；
//  * 可访问名称 = `t(usage.group.*)`，选中态用 `aria-pressed`；
//  * 测试 id 用 `idPrefix` 区分三卡（趋势 `usage-trend-group`、分布 `usage-dist-group`、
//    费用 `usage-cost-group`），不改动任何查询键。
import { Button } from "@/components/ui/button";
import type { TFn } from "@/lib/usage/range";
import type { DistributionGroup } from "@/types/usageV2";

/** 卡片视图值：`total` 仅前端呈现，不是后端 `DistributionGroup`。 */
export type UsageViewGroup = DistributionGroup | "total";

/** 三卡与页面共用的维度顺序。 */
export const DIMENSION_ORDER: readonly DistributionGroup[] = [
  "model",
  "tool",
  "billingProfile",
  "project",
];

/** 含「全部」的五维顺序（趋势卡；全部恒在最后）。 */
export const TREND_VIEW_ORDER: readonly UsageViewGroup[] = [...DIMENSION_ORDER, "total"];

/**
 * 维度按钮文案键：`model` 用 `usage.group.modelTokens`（「按模型」），
 * 旧分享的「按供应商/模型」（`usage.group.model`）保持不变；`total` 用既有 `usage.trend.all`。
 */
export function dimensionLabelKey(dim: UsageViewGroup): string {
  return dim === "model"
    ? "usage.group.modelTokens"
    : dim === "total"
      ? "usage.trend.all"
      : `usage.group.${dim}`;
}

export interface UsageDimensionButtonsProps {
  /** 当前选中项；传 `total` 仅当 `options` 含 `total` */
  groupBy: UsageViewGroup;
  onChange(groupBy: UsageViewGroup): void;
  /** 测试 id 前缀（不含末尾连字符），例如 `usage-trend-group` */
  idPrefix: string;
  t: TFn;
  /** 显式有序选项（默认原四维）；趋势卡传 `TREND_VIEW_ORDER` 加「全部」 */
  options?: readonly UsageViewGroup[];
}

export function UsageDimensionButtons({
  groupBy,
  onChange,
  idPrefix,
  t,
  options = DIMENSION_ORDER,
}: UsageDimensionButtonsProps) {
  return (
    <div className="flex flex-wrap items-center gap-1.5">
      {options.map((dim) => (
        <Button
          key={dim}
          size="sm"
          variant={dim === groupBy ? "default" : "outline"}
          aria-pressed={dim === groupBy}
          data-testid={`${idPrefix}-${dim}`}
          onClick={() => onChange(dim)}
        >
          {t(dimensionLabelKey(dim))}
        </Button>
      ))}
    </div>
  );
}
