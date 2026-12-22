// 用量分布卡（V2 Task 12）——四维 Token 分布，默认 Top5，命中率与相对条，无美元列。
//
// 两种导出：
//  * `UsageDistributionBody`：**无 Card 外壳**，供页面放进 `UsageFold`（避免卡中卡）；
//  * `UsageDistributionCard`：保留 Card 壳的独立形态（直接渲染 / 既有测试）。
//
// 行名分派（2026-12-09 Task 5 起统一到 `distributionV2.groupDisplayName`，费用组头同源）：
//  * billingProfile（渠道）：BillingProfile/Alias/Provider 用 `displayProvider`；Unassigned
//    用 i18n 键（全局一行，**不附工具**）；Ambiguous 用 i18n 键；
//  * tool：工具显示标签；
//  * model：`displayProvider` 或 i18n 键 + ` / ` + 原始 `modelId`（空串 → 未知模型）；
//    Unassigned 附工具上下文、Ambiguous 附原始 provider（缺失退工具）；同显示名跨工具合并；
//  * project：原文（空键 → 未知项目），完整名保留 title。
// 原始 provider 与完整模型保留在 title/tooltip；展示层不改写账本身份。
// Token 数值只显示万/亿缩写，不再挂完整千分位 hover 值（2026-10-19 用户裁决）。
// 占比纯层在 `distributionV2.ts`（Top5 与旧固定分享的 10 行上限互不影响）。
// 四维按钮复用共享 `UsageDimensionButtons`（模型 → 工具 → 渠道 → 项目，Task 4 建立）。
import { Fragment } from "react";
import { Button } from "@/components/ui/button";
import { Card, CardAction, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { UsageDimensionButtons } from "@/components/usage/UsageDimensionButtons";
import { DIST_MIN_BAR_PCT } from "@/lib/usage/distribution";
import {
  DIST_TOP_ROWS,
  distributionV2Rows,
  distributionV2View,
  groupDisplayName,
  type DistributionV2Row,
} from "@/lib/usage/distributionV2";
import { EM_DASH, fmtPct, fmtTokens } from "@/lib/usage/format";
import { getLang } from "@/lib/usage/lang";
import type { TFn } from "@/lib/usage/range";
import type { DistributionGroup, DistributionRow } from "@/types/usageV2";

export interface UsageDistributionBodyProps {
  rows: readonly DistributionRow[] | null | undefined;
  groupBy: DistributionGroup;
  onGroupByChange(groupBy: DistributionGroup): void;
  /** Top5 展开状态由页面顶层持有（折叠卡不重置） */
  expanded: boolean;
  onExpandedChange(expanded: boolean): void;
  t: TFn;
}

/** 行名分派走共享纯层（与费用组头同一口径）；`full` 只在需要保留原始证据时用于 title */
function nameOf(
  row: DistributionV2Row,
  groupBy: DistributionGroup,
  t: TFn
): { text: string; full: string | null } {
  return groupDisplayName(row, groupBy, t);
}

function barPctOf(share: number): string {
  return Math.max(DIST_MIN_BAR_PCT, share * 100).toFixed(1);
}

function DistributionRows({
  rows,
  groupBy,
  expanded,
  onExpandedChange,
  t,
}: Pick<UsageDistributionBodyProps, "rows" | "groupBy" | "expanded" | "onExpandedChange" | "t">) {
  const lang = getLang();
  const all = distributionV2Rows(rows);
  const view = distributionV2View(all, expanded);

  if (view.rows.length === 0) {
    return (
      <p data-testid="usage-empty" className="text-muted-foreground text-sm">
        {t("usage.empty")}
      </p>
    );
  }

  return (
    <div className="space-y-2">
      <div className="grid grid-cols-[minmax(0,1fr)_auto_auto_minmax(80px,1fr)] items-center gap-x-3 gap-y-2 text-sm">
        {view.rows.map((row) => {
          const name = nameOf(row, groupBy, t);
          return (
            <Fragment key={row.key}>
              <span
                data-testid={`usage-dist-${row.key}`}
                className={
                  groupBy === "model" && row.displayModelName
                    ? "min-w-0 leading-snug [overflow-wrap:anywhere]"
                    : "min-w-0 truncate"
                }
                title={name.full ?? undefined}
              >
                {name.text}
              </span>
              <span
                data-testid={`usage-val-${row.key}`}
                className="text-right font-medium whitespace-nowrap tabular-nums"
              >
                {fmtTokens(row.value, lang)}
              </span>
              <span
                data-testid={`usage-hit-${row.key}`}
                className="text-muted-foreground text-right text-xs whitespace-nowrap tabular-nums"
              >
                {row.hitRate === null ? EM_DASH : fmtPct(row.hitRate)}
              </span>
              <span
                data-testid={`usage-dist-bar-${row.key}`}
                className="h-1.5 min-w-0 overflow-hidden rounded-full bg-[var(--usage-track)]"
              >
                <span
                  className="block h-full rounded-full bg-[var(--usage-accent-a)]"
                  style={{ width: `${barPctOf(row.share)}%` }}
                />
              </span>
            </Fragment>
          );
        })}
      </div>

      {all.length > DIST_TOP_ROWS ? (
        <Button
          size="sm"
          variant="ghost"
          data-testid="usage-dist-expand"
          aria-expanded={expanded}
          onClick={() => onExpandedChange(!expanded)}
        >
          {expanded
            ? t("usage.dist.less")
            : t("usage.dist.more", { n: all.length - DIST_TOP_ROWS })}
        </Button>
      ) : null}
    </div>
  );
}

/** 无 Card 外壳的 C 卡体（页面放进 `UsageFold`） */
export function UsageDistributionBody({
  rows,
  groupBy,
  onGroupByChange,
  expanded,
  onExpandedChange,
  t,
}: UsageDistributionBodyProps) {
  return (
    <div data-testid="usage-distribution-body" className="space-y-2">
      <UsageDimensionButtons
        groupBy={groupBy}
        onChange={onGroupByChange}
        idPrefix="usage-dist-group"
        t={t}
      />
      <DistributionRows
        rows={rows}
        groupBy={groupBy}
        expanded={expanded}
        onExpandedChange={onExpandedChange}
        t={t}
      />
    </div>
  );
}

/** 保留 Card 外壳的独立形态 */
export function UsageDistributionCard(props: UsageDistributionBodyProps) {
  const { t } = props;
  return (
    <Card data-testid="usage-distribution-card">
      <CardHeader>
        <CardTitle>{t("usage.card.distribution")}</CardTitle>
        <CardAction>
          <UsageDimensionButtons
            groupBy={props.groupBy}
            onChange={props.onGroupByChange}
            idPrefix="usage-dist-group"
            t={t}
          />
        </CardAction>
      </CardHeader>
      <CardContent>
        <DistributionRows
          rows={props.rows}
          groupBy={props.groupBy}
          expanded={props.expanded}
          onExpandedChange={props.onExpandedChange}
          t={t}
        />
      </CardContent>
    </Card>
  );
}
