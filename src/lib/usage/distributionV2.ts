// V2 分布纯层（Task 12）——C 卡 Top5 与排序/占比的唯一出处。
//
// 与旧 `distribution.ts::distributionRows` 同口径：过滤正行、按 hero 降序、share 为 0–1 分数
// （下限 `DIST_MIN_BAR_PCT / 100`）。**Top5 独立**：旧固定分享的 `DIST_MAX_ROWS=10` 保持不变，
// 本文件只服务看板 C 卡。
import { DIST_MIN_BAR_PCT, distValue } from "@/lib/usage/distribution";
import { usageAgentLabel } from "@/lib/usage/format";
import type { TFn } from "@/lib/usage/range";
import type { UsageSourceId } from "@/types/usage";
import type {
  AttributionKind,
  ChannelKind,
  DistributionGroup,
  DistributionRow,
} from "@/types/usageV2";

/** C 卡默认可见行数；「显示更多」展开剩余行，与固定分享的 10 行上限互不影响。 */
export const DIST_TOP_ROWS = 5;

/**
 * 四维组身份（分布行与费用父组共有的结构化字段）。展示名按同一分派：
 * 模型带渠道上下文、工具走工具标签、项目空键=未知项目、渠道未指定/可能混合走 i18n 键。
 */
export interface GroupIdentity {
  key: string;
  label: string;
  sourceIds: readonly UsageSourceId[];
  billingProfileId: string | null;
  attributionKind: AttributionKind;
  channelKind?: ChannelKind | null;
  channelKey?: string | null;
  displayProvider?: string | null;
  observedProvider?: string | null;
  observedProviders?: readonly string[];
  hasEmptyProvider?: boolean;
  modelId?: string | null;
  modelIds?: readonly string[];
  /** 费用组后端给出的自定义模型显示名（模型维组头用） */
  displayModelName?: string | null;
}

/** 展示名 + 完整证据（title/tooltip）；`full === null` 表示没有额外证据可挂。 */
export interface GroupDisplay {
  text: string;
  full: string | null;
}

const nonEmpty = (value: string | null | undefined): value is string =>
  typeof value === "string" && value.trim() !== "";

function toolsOf(identity: GroupIdentity): string {
  return [...new Set(identity.sourceIds ?? [])].map(usageAgentLabel).join(", ");
}

/** 原始 provider 证据面：多值时用完整列表，只有单个/旧形状时回退单值。 */
function observedEvidenceOf(identity: GroupIdentity): string | null {
  const list = identity.observedProviders ?? [];
  if (list.length > 0) return list.join(", ");
  return identity.observedProvider ?? null;
}

/**
 * 证据完整性提示：组内同时有非空原始 provider 与空 provider（未标注）行时，
 * 非空列表也不代表完整证据 ⇒ tooltip 必须显式说明（unassigned 行不重复标注）。
 */
function unlabeledNoteOf(identity: GroupIdentity, t: TFn): string | null {
  return (identity.observedProviders?.length ?? 0) > 0 && identity.hasEmptyProvider === true
    ? t("usage.cost.unlabeledSource")
    : null;
}

/** 模型展示名：后端自定义名优先，空串回退「未知模型」。 */
function modelTextOf(identity: GroupIdentity, t: TFn): string {
  const raw =
    identity.modelId !== null && identity.modelId !== undefined ? identity.modelId : identity.label;
  const model = raw === "" ? t("usage.label.unknownModel") : raw;
  return nonEmpty(identity.displayModelName) ? identity.displayModelName : model;
}

/**
 * 四维组展示名（分布卡与费用组头共用唯一出处）：
 *  * tool：工具显示标签；空标签回退未知；
 *  * project：原文，空键 = 未知项目（不附渠道/工具上下文）；
 *  * billingProfile：渠道显示名或未指定/可能混合 i18n 文案；原始 provider 进 full；
 *  * model：`显示渠道 / 模型`；未指定按工具拆行、可能混合附原始 provider（缺失退工具）。
 */
export function groupDisplayName(
  identity: GroupIdentity,
  groupBy: DistributionGroup,
  t: TFn,
  toolLabel: (toolId: string) => string = usageAgentLabel
): GroupDisplay {
  if (groupBy === "tool") {
    const tools = [...new Set(identity.sourceIds ?? [])].map(toolLabel).join(", ");
    if (nonEmpty(identity.label)) {
      const text = toolLabel(identity.label);
      return { text: text || tools || t("usage.label.unknownProvider"), full: null };
    }
    return { text: tools || t("usage.label.unknownProvider"), full: null };
  }
  if (groupBy === "project") {
    return nonEmpty(identity.label)
      ? { text: identity.label, full: identity.label }
      : { text: t("usage.label.unknownProject"), full: null };
  }
  if (groupBy === "billingProfile") {
    let text: string;
    switch (identity.channelKind) {
      case "unassigned":
        text = t("usage.label.unassignedChannel");
        break;
      case "ambiguous":
        text = t("usage.label.ambiguousChannel");
        break;
      case "billingProfile":
      case "alias":
      case "provider":
        text = identity.displayProvider || identity.label;
        break;
      default:
        // 兼容旧行形状（channelKind 缺失）：有绑定用 label；未绑定 label 是 i18n 键。
        text = identity.billingProfileId !== null ? identity.label : t(identity.label);
        break;
    }
    const evidence = observedEvidenceOf(identity);
    const withEvidence = evidence && evidence !== text ? `${text} · ${evidence}` : null;
    const note = unlabeledNoteOf(identity, t);
    const full = note
      ? withEvidence
        ? `${withEvidence} · ${note}`
        : `${text} · ${note}`
      : withEvidence;
    return { text, full };
  }

  // model 维度
  const model = modelTextOf(identity, t);
  const rawModel = identity.modelIds?.join(", ") ?? identity.modelId ?? identity.label;
  const evidence = observedEvidenceOf(identity);
  let text: string;
  switch (identity.channelKind) {
    case "unassigned": {
      const tools = toolsOf(identity);
      const base = t("usage.label.unassignedChannel");
      text = `${tools ? `${base} · ${tools}` : base} / ${model}`;
      break;
    }
    case "ambiguous": {
      const context = evidence ?? toolsOf(identity);
      const base = t("usage.label.ambiguousChannel");
      text = `${context ? `${base} · ${context}` : base} / ${model}`;
      break;
    }
    case "billingProfile":
    case "alias":
    case "provider":
      text = `${identity.displayProvider ?? ""} / ${model}`;
      break;
    default:
      text =
        identity.billingProfileId !== null
          ? identity.label
          : `${t("usage.label.unassignedChannel")} / ${identity.label}`;
      break;
  }
  const evidenceForTitle = evidence ?? identity.displayProvider;
  const base =
    identity.channelKind !== null && identity.channelKind !== undefined && evidenceForTitle
      ? `${evidenceForTitle} / ${rawModel === "" ? t("usage.label.unknownModel") : rawModel}`
      : identity.displayModelName
        ? `${text} · ${rawModel}`
        : text;
  const note = unlabeledNoteOf(identity, t);
  return { text, full: note ? `${base} · ${note}` : base };
}

export interface DistributionV2Row {
  key: string;
  label: string;
  /** hero 口径：`requestTotal + output` */
  value: number;
  /** 0–1 分数，已夹到 `DIST_MIN_BAR_PCT / 100` 下限与 1 上限 */
  share: number;
  /** 0–1 分数；不可得为 `null`（组件出 `—`，绝不填 0） */
  hitRate: number | null;
  billingProfileId: string | null;
  attributionKind: AttributionKind;
  sourceIds: readonly UsageSourceId[];
  /** 渠道稳定键；tool/project 维度为 null。 */
  channelKind: ChannelKind | null;
  /** 展示用渠道名（别名映射后的显示名）。 */
  displayProvider: string | null;
  /** 账本原始 provider（证据面，仅供 title/tooltip）。 */
  observedProvider: string | null;
  /** 该分组内全部去重后的非空原始 provider（title/tooltip 的完整证据面）。 */
  observedProviders: readonly string[];
  /** 该分组是否混入未标注来源（原始 provider 为空）的行。 */
  hasEmptyProvider: boolean;
  /** 原始模型 ID（空串 = 未知模型）；tool/project/渠道维度为 null。 */
  modelId: string | null;
  modelIds?: readonly string[];
  displayModelName?: string | null;
}

function hitRateOf(row: DistributionRow): number | null {
  if (row.metrics?.cacheReadIncomplete) return null;
  const v = row.metrics?.cacheHitRate;
  if (typeof v !== "number" || !Number.isFinite(v)) return null;
  return Math.min(1, Math.max(0, v));
}

/**
 * 全部正值行（降序）。`null` / `undefined` / 空数组 → `[]`；零值、负值、非有限值直接丢弃
 * （零值不成行，空态由调用方渲染「暂无数据」）。
 */
export function distributionV2Rows(
  rows: readonly DistributionRow[] | null | undefined
): DistributionV2Row[] {
  const candidates = (rows ?? [])
    .map((row) => ({
      key: row.key,
      label: row.label,
      value: distValue(row),
      hitRate: hitRateOf(row),
      billingProfileId: row.billingProfileId,
      attributionKind: row.attributionKind,
      sourceIds: row.sourceIds,
      channelKind: row.channelKind ?? null,
      displayProvider: row.displayProvider ?? null,
      observedProvider: row.observedProvider ?? null,
      observedProviders: row.observedProviders ?? [],
      hasEmptyProvider: row.hasEmptyProvider ?? false,
      modelId: row.modelId ?? null,
      modelIds: row.modelIds,
      displayModelName: row.displayModelName,
    }))
    .filter((row) => row.value > 0)
    .sort((a, b) => b.value - a.value);

  const max = candidates[0]?.value ?? 0;
  return candidates.map((row) => ({
    ...row,
    share:
      max > 0
        ? Math.min(1, Math.max(DIST_MIN_BAR_PCT / 100, row.value / max))
        : DIST_MIN_BAR_PCT / 100,
  }));
}

/** 折叠视图：未展开时前 `DIST_TOP_ROWS` 行 + 被折叠行数；展开时全量。 */
export function distributionV2View(
  all: readonly DistributionV2Row[],
  expanded: boolean
): { rows: DistributionV2Row[]; moreCount: number } {
  if (expanded) return { rows: [...all], moreCount: 0 };
  return {
    rows: all.slice(0, DIST_TOP_ROWS),
    moreCount: Math.max(0, all.length - DIST_TOP_ROWS),
  };
}
