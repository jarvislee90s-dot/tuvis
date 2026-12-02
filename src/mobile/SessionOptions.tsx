// T08：会话选项共享槽位（宽屏按字段短标签 / 窄屏单行摘要 / 手机底部 Sheet）。
//
// 设计依据 docs/engineering/specs/2026-11-22-remote-web-workspace-ui-design.md §9。
//
// 纪律：
// - **字段只来自已有能力提供者**：终端模式/权限来自 GET /session-mode 的 groups；
//   ZCode 协作模式与 provider/model/thought 来自 session.selection。本模块不发明
//   字段、不把同名模式当权限、不给单轴工具补第二轴。
// - **各来源继续拥有写入/回读契约**：槽位只负责呈现与收集一次 Apply 的字段改动，
//   真正的写请求由调用方注入的 onApply 完成（终端 = sessionModeSwitch；ZCode =
//   既有 selection/mode tagged action）。槽位本身绝不发送消息、入队或终止。
// - **四类可用性**：editable（有当前值且有可写路径）、readOnly（有当前值但无已证实
//   写路径）、unavailable（有已证实阻断，附原因）、unsupported（不占工具带、面板
//   里也不渲染）。
// - **回执如实**：只有 confirmed 才显示「已生效」；accepted/unknown/failed 保留
//   最后已知真实值，并给出重新核对入口。迟到的旧会话写入结果不得贴到新会话。
import {
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { createPortal } from "react-dom";
import { AlertTriangle, ChevronDown, SlidersHorizontal } from "lucide-react";
import i18n from "@/i18n";
import { formatInvokeError } from "@/lib/invokeError";
import { getAgentLabel } from "@/lib/agentBadge";
import {
  ApiError,
  appFormPendingCopy,
  fetchSessionMode,
  sessionModeSwitch,
  type MamMode,
  type ModeGroupView,
  type SessionModeView,
} from "./api";
import { currentPairingEpoch, isPairingEpochCurrent } from "./pairing-epoch";
import {
  TERMINAL_MODE_OPERATION_CHANNEL,
  beginSessionOptionOperation,
  beginSessionOptionRead,
  finishSessionOptionOperation,
  isSessionOptionOperationBusy,
  sessionOptionOperationRevision,
  sessionOptionOperationStoreRevision,
  sessionOptionNeedsRecheck,
  sessionOptionRecheckRevision,
  sessionOptionRecheckFields,
  setSessionOptionNeedsRecheck,
  shouldAcceptSessionOptionRead,
  subscribeSessionOptionOperations,
} from "./session-option-operations";
import type { CollaborationMode, SelectionView } from "@/lib/api/zcodeControl";
import { modeGroups } from "./ModeBar";

export interface SessionOptionChoice {
  value: string;
  label: string;
}

/** 统一字段投影（task-8 brief 的逐字契约）。 */
export interface SessionOption {
  key: string;
  label: string;
  current: string | null;
  availability: "editable" | "readOnly" | "unavailable" | "unsupported";
  choices: readonly SessionOptionChoice[];
  reason?: string;
}

export interface SessionOptionChange {
  key: string;
  value: string;
}

export type SessionOptionWriteState = "confirmed" | "accepted" | "unknown" | "failed";

export interface SessionOptionWriteOutcome {
  key: string;
  state: SessionOptionWriteState;
  message?: string | null;
  /** 写入尚未开始时保留用户编辑，等待重新核对。 */
  preserveDraft?: boolean;
}

export interface SessionOptionDraftResult {
  draft: Record<string, string>;
  notice?: string | null;
}

export interface SessionOptionsSlotProps {
  sessionId: string;
  toolLabel: string;
  sessionLabel: string;
  options: readonly SessionOption[];
  /** 调用方写入在途（例如同一面板的另一个 POST）；应用按钮一并禁用。 */
  busy?: boolean;
  /** 打开面板触发的权威重读在途：期间不允许用旧草案 Apply。 */
  refreshing?: boolean;
  requiresRecheck?: boolean;
  onApply: (
    changes: readonly SessionOptionChange[]
  ) => Promise<readonly SessionOptionWriteOutcome[]> | readonly SessionOptionWriteOutcome[];
  /** 未知/失败/待回读后的重新核对（重拉权威 GET）。返回 false = 本轮 GET 未落地
   *  （工具带据此保留既有状态提示，不得清空）。 */
  onRecheck?: () => void | boolean | Promise<void | boolean>;
  /** 关联字段的本地草案归约（ZCode：provider→model→thought）。 */
  reduceDraft?: (
    draft: Readonly<Record<string, string>>,
    key: string,
    value: string
  ) => SessionOptionDraftResult;
  /** 关联字段的动态候选（ZCode：模型目录随 provider 变化）。 */
  choicesFor?: (
    option: SessionOption,
    draft: Readonly<Record<string, string>>
  ) => readonly SessionOptionChoice[];
  /** 面板打开时通知来源重读权威值（终端：重拉 /session-mode）。 */
  onOpen?: () => void | Promise<void>;
  /** 按当前草案重算字段：可用性与候选值随 provider/model 联动。 */
  optionsForDraft?: (draft: Readonly<Record<string, string>>) => readonly SessionOption[];
  /** F09：最近一次非操作性状态透传（失败/结果未知/已提交待核对）。父层在
   *  手机收起 Sheet 后把提示保留在 status-row；重新打开不清空。 */
  onNoticeChange?: (notice: string | null) => void;
  className?: string;
}

export const ZCODE_OPTION_KEYS = {
  collaboration: "zcode.collaboration",
  provider: "zcode.provider",
  model: "zcode.model",
  thought: "zcode.thought",
} as const;

const ZCODE_MODE_LABEL_KEYS: Record<CollaborationMode, string> = {
  plan: "mobile.zcodeControl.modePlan",
  build: "mobile.zcodeControl.modeBuild",
  guarded: "mobile.zcodeControl.modeGuarded",
  yolo: "mobile.zcodeControl.modeYolo",
  edit: "mobile.zcodeControl.modeEdit",
};

const ZCODE_TARGET_MODES: readonly CollaborationMode[] = ["plan", "build", "guarded", "yolo"];

/** 当前值 → 选择项 value：先按 value 精确匹配，再按 label 匹配（provider 的 current
 *  是宿主标签、value 是 providerId）。匹配不到 = 该字段没有可用的合法当前值。 */
function currentChoiceValue(option: SessionOption): string | null {
  if (option.current === null) return null;
  const byValue = option.choices.find((choice) => choice.value === option.current);
  if (byValue) return byValue.value;
  const byLabel = option.choices.find((choice) => choice.label === option.current);
  return byLabel?.value ?? null;
}

function choiceLabel(option: SessionOption, value: string): string {
  return option.choices.find((choice) => choice.value === value)?.label ?? value;
}

/** 放宽权限的 wire 判据：codex/kimi 权限组的 bypass（完全信任/永不询问）与 ZCode
 *  协作模式的 yolo（完全访问）。不以「字段叫模式」推断权限。 */
function isWideningValue(option: SessionOption, value: string): boolean {
  if (option.key === ZCODE_OPTION_KEYS.collaboration) return value === "yolo";
  if (option.key === "permission" || option.key.endsWith(".permission")) {
    if (value === "bypass") return true;
    return /完全信任|永不询问|完全访问/.test(choiceLabel(option, value));
  }
  return false;
}

function isWidenedCurrent(option: SessionOption): boolean {
  const value = currentChoiceValue(option);
  if (value !== null && isWideningValue(option, value)) return true;
  return /完全信任|永不询问|完全访问/.test(option.current ?? "");
}

/** 终端模式/权限投影：只读 GET /session-mode 的 groups（含旧后端单轴回落）。 */
export function projectTerminalModeOptions(
  view: SessionModeView | null,
  context: {
    questionPending?: boolean;
    busy?: boolean;
    blockedReason?: string | null;
    readOnlyReason?: string | null;
  } = {}
): SessionOption[] {
  if (view === null || view.switchKind === "unsupported" || view.structure === "none") return [];
  const groups = modeGroups(view);
  const questionPending = context.questionPending ?? view.questionPending === true;
  const blockedReason =
    context.blockedReason ??
    (questionPending ? i18n.t("mobile.mode.questionPendingHint") : null) ??
    (context.busy ? i18n.t("mobile.sessionOptions.busyReason") : null);
  return groups.map((group) => {
    const current =
      group.currentLabel ?? group.tiers.find((tier) => tier.mode === group.current)?.label ?? null;
    const choices = group.tiers
      .filter((tier) => tier.selectable)
      .map((tier) => ({ value: tier.mode, label: tier.label }));
    if (group.current === null || current === null) {
      return {
        key: group.id,
        label: group.label,
        current: null,
        availability: "unavailable",
        choices,
        reason: i18n.t("mobile.mode.unknownHint"),
      };
    }
    if (blockedReason !== null && blockedReason !== undefined) {
      return {
        key: group.id,
        label: group.label,
        current,
        availability: "unavailable",
        choices,
        reason: blockedReason,
      };
    }
    // 旧后端（tiers 为空）只有回显、没有逐档目标；只有一个可选档也不足以构成
    // 有意义的切换（与 ZCode 的 choices.length < 2 同口径）——如实只读。
    const knownCurrent = choices.some((choice) => choice.value === group.current);
    if (choices.length < 2 || !knownCurrent) {
      return {
        key: group.id,
        label: group.label,
        current,
        availability: "readOnly",
        choices: [],
        reason: context.readOnlyReason ?? i18n.t("mobile.sessionOptions.readOnlyReason"),
      };
    }
    return {
      key: group.id,
      label: group.label,
      current,
      availability: "editable",
      choices,
    };
  });
}

interface ZcodeCatalog {
  provider: string;
  models: readonly { modelId: string; thoughtLevels: string[] }[];
  model: string;
  levels: readonly string[];
  thought: string;
}

/** 从 selection + 本地草案解析当前合法组合（只从宿主目录取值）。
 *
 * `fillDefaults` 只用于**草案编辑**（provider 变化后为模型/强度挑宿主首项）；
 * 提交前 [[resolveZcodeSelection]] 用 `false`——宿主没给确认值时不替用户默认。 */
function resolveZcodeCatalog(
  selection: SelectionView,
  draft: Readonly<Record<string, string>>,
  fillDefaults = true
): ZcodeCatalog {
  const providers = selection.providers ?? [];
  const providerId = draft[ZCODE_OPTION_KEYS.provider] ?? selection.provider;
  const group = providers.find((candidate) => candidate.providerId === providerId);
  const models =
    group?.models ??
    (providerId === selection.provider ? selection.models : ([] as typeof selection.models));
  const preferredModel = draft[ZCODE_OPTION_KEYS.model] ?? selection.model;
  const exact = models.find((candidate) => candidate.modelId === preferredModel);
  const defaultModel = fillDefaults
    ? ((providerId === selection.provider
        ? models.find((candidate) => candidate.modelId === selection.model)
        : undefined) ??
      models[0] ??
      null)
    : null;
  const model = exact ?? defaultModel;
  const levels = model?.thoughtLevels ?? [];
  const preferredThought = draft[ZCODE_OPTION_KEYS.thought] ?? selection.thought;
  const thought =
    preferredThought !== null && levels.includes(preferredThought)
      ? preferredThought
      : fillDefaults
        ? (levels[0] ?? "")
        : "";
  return {
    provider: providerId,
    models,
    model: model?.modelId ?? "",
    levels,
    thought,
  };
}

/** ZCode 关联选择的本地归约：provider 变化更新模型目录，模型变化重检思考强度。 */
export function reduceZcodeDraft(
  selection: SelectionView,
  draft: Readonly<Record<string, string>>,
  key: string,
  value: string
): SessionOptionDraftResult {
  const next: Record<string, string> = { ...draft };
  if (key === ZCODE_OPTION_KEYS.provider) {
    const group = (selection.providers ?? []).find((candidate) => candidate.providerId === value);
    if (group === undefined) return { draft: next, notice: null };
    next[ZCODE_OPTION_KEYS.provider] = value;
    const model = group.models[0] ?? null;
    next[ZCODE_OPTION_KEYS.model] = model?.modelId ?? "";
    const levels = model?.thoughtLevels ?? [];
    const previousThought = draft[ZCODE_OPTION_KEYS.thought];
    const keep = previousThought !== undefined && levels.includes(previousThought);
    next[ZCODE_OPTION_KEYS.thought] = keep ? previousThought : (levels[0] ?? "");
    if (!keep && levels.length > 0) {
      return {
        draft: next,
        notice: i18n.t("mobile.sessionOptions.noticeThought", {
          value: next[ZCODE_OPTION_KEYS.thought],
        }),
      };
    }
    return { draft: next, notice: null };
  }
  if (key === ZCODE_OPTION_KEYS.model) {
    const catalog = resolveZcodeCatalog(selection, draft);
    const model = catalog.models.find((candidate) => candidate.modelId === value);
    if (model === undefined) return { draft: next, notice: null };
    next[ZCODE_OPTION_KEYS.model] = value;
    const previousThought = draft[ZCODE_OPTION_KEYS.thought];
    const keep = previousThought !== undefined && model.thoughtLevels.includes(previousThought);
    next[ZCODE_OPTION_KEYS.thought] = keep ? previousThought : (model.thoughtLevels[0] ?? "");
    return {
      draft: next,
      notice:
        !keep && model.thoughtLevels.length > 0
          ? i18n.t("mobile.sessionOptions.noticeThought", {
              value: next[ZCODE_OPTION_KEYS.thought],
            })
          : null,
    };
  }
  if (key === ZCODE_OPTION_KEYS.thought) {
    const catalog = resolveZcodeCatalog(selection, draft);
    if (!catalog.levels.includes(value)) return { draft: next, notice: null };
  }
  next[key] = value;
  return { draft: next, notice: null };
}

/** ZCode 当前合法三元组（提交前最后一道归一：不把非法组合送上网）。 */
export function resolveZcodeSelection(
  selection: SelectionView,
  draft: Readonly<Record<string, string>>
): { provider: string; model: string; thought: string } | null {
  const catalog = resolveZcodeCatalog(selection, draft, false);
  if (catalog.model === "" || catalog.thought === "") return null;
  return { provider: catalog.provider, model: catalog.model, thought: catalog.thought };
}

/** ZCode 动态候选：provider 列表 / 当前 provider 的模型 / 当前模型的强度。 */
export function zcodeChoicesFor(
  selection: SelectionView,
  key: string,
  draft: Readonly<Record<string, string>>
): readonly SessionOptionChoice[] | null {
  if (key === ZCODE_OPTION_KEYS.provider) {
    return (selection.providers ?? []).map((group) => ({
      value: group.providerId,
      label: group.label,
    }));
  }
  const catalog = resolveZcodeCatalog(selection, draft);
  if (key === ZCODE_OPTION_KEYS.model) {
    return catalog.models.map((model) => ({ value: model.modelId, label: model.modelId }));
  }
  if (key === ZCODE_OPTION_KEYS.thought) {
    return catalog.levels.map((level) => ({ value: level, label: level }));
  }
  return null;
}

/** ZCode 字段投影：协作模式独立于 provider/model/thought；能力关闭 → unavailable。
 *
 * `context.draft` 用于 Sheet 内的关联重算：provider 变化后模型目录/可用性必须随之
 * 重算，模型变化后思考档位同理。字段的 `current` 始终是**宿主确认的当前值**（不是
 * 草案值），草案只影响 choices/availability；这样 Apply 的变更判定不会把草案当已生效。
 * 宿主没有给出确认的当前 model/thought 时，绝不用目录首项冒充当前值：字段标为
 * `unavailable` 并说明需在主机重新选择。 */
export function projectZcodeOptions(
  selection: SelectionView | null,
  context: {
    selectionEnabled: boolean;
    selectionReason?: string | null;
    modeEnabled: boolean;
    modeReason?: string | null;
    blockedReason?: string | null;
    draft?: Readonly<Record<string, string>>;
  }
): SessionOption[] {
  if (selection === null) return [];
  const options: SessionOption[] = [];
  const blockedReason = context.blockedReason ?? null;
  const draft = context.draft ?? {};
  const hasDraft = context.draft !== undefined;
  const disabledReason =
    blockedReason ?? context.selectionReason ?? i18n.t("mobile.sessionOptions.unavailable");

  const modeView = selection.mode ?? null;
  if (modeView !== null) {
    const effectiveMode = modeView.effectiveMode ?? null;
    const current = effectiveMode === null ? null : i18n.t(ZCODE_MODE_LABEL_KEYS[effectiveMode]);
    // 兼容读值 edit 不作为可选目标（与旧工具栏的 disabled option 同义）。
    const choices = ZCODE_TARGET_MODES.map((mode) => ({
      value: mode,
      label: i18n.t(ZCODE_MODE_LABEL_KEYS[mode]),
    }));
    if (effectiveMode === null || current === null) {
      options.push({
        key: ZCODE_OPTION_KEYS.collaboration,
        label: i18n.t("mobile.zcodeControl.modeAria"),
        current: null,
        availability: "unavailable",
        choices,
        reason: context.modeReason ?? i18n.t("mobile.sessionOptions.unknownValue"),
      });
    } else if (effectiveMode === "edit") {
      options.push({
        key: ZCODE_OPTION_KEYS.collaboration,
        label: i18n.t("mobile.zcodeControl.modeAria"),
        current,
        availability: "readOnly",
        choices,
        reason: i18n.t("mobile.sessionOptions.editReadOnlyReason"),
      });
    } else if (!context.modeEnabled || blockedReason !== null) {
      options.push({
        key: ZCODE_OPTION_KEYS.collaboration,
        label: i18n.t("mobile.zcodeControl.modeAria"),
        current,
        availability: "unavailable",
        choices,
        reason: blockedReason ?? context.modeReason ?? i18n.t("mobile.sessionOptions.unavailable"),
      });
    } else {
      options.push({
        key: ZCODE_OPTION_KEYS.collaboration,
        label: i18n.t("mobile.zcodeControl.modeAria"),
        current,
        availability: "editable",
        choices,
      });
    }
  }

  const providers = selection.providers ?? [];
  const actualProviderGroup = providers.find(
    (candidate) => candidate.providerId === selection.provider
  );
  const actualModels = actualProviderGroup?.models ?? selection.models;
  const actualModel =
    actualModels.find((candidate) => candidate.modelId === selection.model) ?? null;
  const actualLevels = actualModel?.thoughtLevels ?? [];
  const actualThought =
    selection.thought !== null && actualLevels.includes(selection.thought)
      ? selection.thought
      : null;

  // 草案侧：provider/model/thought 的当前合法组合（决定 choices 与 availability）。
  const draftProvider = draft[ZCODE_OPTION_KEYS.provider] ?? selection.provider;
  const draftProviderGroup = providers.find((candidate) => candidate.providerId === draftProvider);
  const draftModels =
    draftProviderGroup?.models ??
    (draftProvider === selection.provider ? selection.models : ([] as typeof selection.models));
  const draftModelId = draft[ZCODE_OPTION_KEYS.model] ?? selection.model;
  const draftModel = draftModels.find((candidate) => candidate.modelId === draftModelId) ?? null;
  const draftLevels = draftModel?.thoughtLevels ?? [];
  const draftThought = draft[ZCODE_OPTION_KEYS.thought] ?? selection.thought;
  const draftThoughtValid =
    draftThought !== null && draftThought !== undefined && draftLevels.includes(draftThought);

  const availabilityFor = (
    valid: boolean,
    choices: readonly SessionOptionChoice[],
    missingReason: string
  ): Pick<SessionOption, "availability" | "reason"> => {
    if (!context.selectionEnabled) {
      return { availability: "unavailable", reason: disabledReason };
    }
    if (!valid) {
      return { availability: "unavailable", reason: missingReason };
    }
    if (choices.length < 2) {
      return {
        availability: "readOnly",
        reason: i18n.t("mobile.sessionOptions.readOnlyReason"),
      };
    }
    return { availability: "editable" };
  };

  if (providers.length > 0) {
    const current = hasDraft
      ? (draftProviderGroup?.label ?? draftProvider)
      : (actualProviderGroup?.label ?? selection.provider);
    const choices = providers.map((group) => ({
      value: group.providerId,
      label: group.label,
    }));
    options.push({
      key: ZCODE_OPTION_KEYS.provider,
      label: i18n.t("mobile.zcodeControl.providerAria"),
      current,
      choices,
      ...(choices.some((choice) => choice.value === selection.provider)
        ? availabilityFor(true, choices, i18n.t("mobile.sessionOptions.unknownValue"))
        : {
            availability: "unavailable" as const,
            reason: i18n.t("mobile.sessionOptions.unknownValue"),
          }),
    });
  }

  const modelChoices = draftModels.map((model) => ({
    value: model.modelId,
    label: model.modelId,
  }));
  options.push({
    key: ZCODE_OPTION_KEYS.model,
    label: i18n.t("mobile.zcodeControl.modelAria"),
    current: hasDraft ? (draftModel?.modelId ?? null) : (actualModel?.modelId ?? null),
    choices: modelChoices,
    ...availabilityFor(
      draftModel !== null,
      modelChoices,
      i18n.t("mobile.sessionOptions.missingModel")
    ),
  });

  if (draftLevels.length > 0) {
    const thoughtChoices = draftLevels.map((level) => ({ value: level, label: level }));
    options.push({
      key: ZCODE_OPTION_KEYS.thought,
      label: i18n.t("mobile.zcodeControl.thoughtAria"),
      current: hasDraft ? (draftThoughtValid ? draftThought : null) : actualThought,
      choices: thoughtChoices,
      ...availabilityFor(
        draftThoughtValid,
        thoughtChoices,
        i18n.t("mobile.sessionOptions.missingThought")
      ),
    });
  }

  return options;
}

/** 一次 Apply 只提交真正偏离**宿主已确认当前值**的字段。
 *
 * 基线取自已落地投影（不是草案投影）：provider 变化后模型目录换组，草案里的
 * model 值可能不在新 choices 里，仍必须与旧当前值比较得出「已改动」。
 * `readOnly` 字段也要纳入：关联归约可能把它们改成合法的新目录值（例如换模型后
 * 强度只有一档 → 字段只读但草案值已随宿主目录更新），提交三元组时必须带上。 */
function collectChanges(
  options: readonly SessionOption[],
  draft: Readonly<Record<string, string>>,
  baseline: ReadonlyMap<string, string>
): SessionOptionChange[] {
  const changes: SessionOptionChange[] = [];
  for (const option of options) {
    if (option.availability !== "editable" && option.availability !== "readOnly") continue;
    const current = baseline.get(option.key) ?? null;
    const value = draft[option.key];
    if (value !== undefined && (current === null || value !== current)) {
      changes.push({ key: option.key, value });
    }
  }
  return changes;
}

function initialDraft(options: readonly SessionOption[]): Record<string, string> {
  const draft: Record<string, string> = {};
  for (const option of options) {
    if (option.availability !== "editable") continue;
    const value = currentChoiceValue(option);
    if (value !== null) draft[option.key] = value;
  }
  return draft;
}

interface SummaryView {
  text: string;
  aria: string;
  widened: string | null;
}

function summarizeOptions(options: readonly SessionOption[]): SummaryView {
  const model = options.find((option) => option.key === ZCODE_OPTION_KEYS.model);
  const thought = options.find((option) => option.key === ZCODE_OPTION_KEYS.thought);
  const collaboration = options.find((option) => option.key === ZCODE_OPTION_KEYS.collaboration);
  const mode = options.find((option) => option.key === "mode");
  const ariaParts: string[] = [];
  const textParts: string[] = [];
  if (model?.current !== null && model?.current !== undefined) {
    ariaParts.push(`${model.label} ${model.current}`);
    textParts.push(model.current);
  }
  if (thought?.current !== null && thought?.current !== undefined) {
    ariaParts.push(`${thought.label} ${thought.current}`);
    textParts.push(thought.current);
  }
  if (textParts.length === 0) {
    const fallback = collaboration ?? mode;
    if (fallback?.current !== null && fallback?.current !== undefined) {
      ariaParts.push(`${fallback.label} ${fallback.current}`);
      textParts.push(fallback.current);
    }
  }
  if (textParts.length === 0) {
    const first = options.find((option) => option.current !== null);
    if (first?.current !== null && first?.current !== undefined) {
      ariaParts.push(`${first.label} ${first.current}`);
      textParts.push(first.current);
    }
  }
  const widenedOption = options.find((option) => isWidenedCurrent(option));
  const widened =
    widenedOption === undefined || widenedOption.current === null
      ? null
      : `${widenedOption.label}: ${widenedOption.current}`;
  const ariaSummary = [ariaParts.join(", "), widened === null ? "" : widened]
    .filter(Boolean)
    .join(", ");
  return {
    text: textParts.join(" · ") || i18n.t("mobile.sessionOptions.summaryFallback"),
    aria: i18n.t("mobile.sessionOptions.summaryAria", {
      summary: ariaSummary || i18n.t("mobile.sessionOptions.summaryFallback"),
    }),
    widened,
  };
}

function FieldStatus({ outcome }: { outcome: SessionOptionWriteOutcome | undefined }) {
  if (outcome === undefined) return null;
  if (outcome.state === "confirmed") {
    return (
      <span
        data-field-state="confirmed"
        className="text-[11px] text-emerald-600 dark:text-emerald-400"
      >
        {i18n.t("mobile.sessionOptions.writeConfirmed")}
      </span>
    );
  }
  if (outcome.state === "accepted") {
    return (
      <span data-field-state="accepted" className="text-[11px] text-amber-700 dark:text-amber-400">
        {i18n.t("mobile.sessionOptions.writeAccepted")}
      </span>
    );
  }
  if (outcome.state === "unknown") {
    // 未知不是失败：用中性说明，与权威状态行的「结果未知 + 重新核对」同口径。
    return (
      <span data-field-state="unknown" className="text-[11px] text-[var(--mut)]">
        {i18n.t("mobile.sessionOptions.writeUnknown")}
      </span>
    );
  }
  return (
    <span data-field-state={outcome.state} className="text-[11px] text-rose-600 dark:text-rose-400">
      {outcome.message ?? i18n.t("mobile.sessionOptions.writeUnknown")}
    </span>
  );
}

/** 共享选项槽：调用方传入字段投影与写入契约；本组件不触碰消息/队列/终止。 */
export default function SessionOptionsSlot({
  sessionId,
  toolLabel,
  sessionLabel,
  options,
  busy = false,
  refreshing = false,
  requiresRecheck = false,
  onApply,
  onRecheck,
  reduceDraft,
  choicesFor,
  onOpen,
  optionsForDraft,
  onNoticeChange,
  className,
}: SessionOptionsSlotProps) {
  const [open, setOpen] = useState(false);
  const [focusKey, setFocusKey] = useState<string | null>(null);
  const [draft, setDraft] = useState<Record<string, string>>({});
  const [notice, setNotice] = useState<string | null>(null);
  const [outcomes, setOutcomes] = useState<readonly SessionOptionWriteOutcome[]>([]);
  const [pendingWiden, setPendingWiden] = useState<SessionOptionChange | null>(null);
  const [applying, setApplying] = useState(false);
  const [rechecking, setRechecking] = useState(false);
  /** 软键盘抬升量（visual viewport 与布局视口的差）：手机底部 Sheet 的主操作行
   *  不得被键盘盖住。无 visualViewport 的环境（桌面/jsdom）恒为 0。 */
  const [keyboardOffset, setKeyboardOffset] = useState(0);
  const triggerRef = useRef<HTMLElement | null>(null);
  const sheetRef = useRef<HTMLDivElement | null>(null);
  const widenRef = useRef<HTMLDivElement | null>(null);
  const sessionRef = useRef(sessionId);
  const previousSessionRef = useRef(sessionId);
  /** 本次 Sheet 内被用户直接改过的字段（关联归约自动带出的字段不在此列，
   *  由「草案是否仍等于旧基线」判定保护）。 */
  const touchedKeysRef = useRef(new Set<string>());
  /** 打开 Sheet 时的宿主基线：重读返回后用它判断哪些字段「未被用户动过」。 */
  const baselineAtOpenRef = useRef<Map<string, string> | null>(null);
  const titleId = useId();
  const widenTitleId = useId();

  useLayoutEffect(() => {
    sessionRef.current = sessionId;
  }, [sessionId]);

  useEffect(() => {
    if (previousSessionRef.current === sessionId) return;
    previousSessionRef.current = sessionId;
    setOpen(false);
    setDraft({});
    setOutcomes([]);
    setPendingWiden(null);
    setNotice(null);
    setApplying(false);
    setRechecking(false);
    touchedKeysRef.current = new Set();
    baselineAtOpenRef.current = null;
  }, [sessionId]);

  /** 宿主已确认当前值（基线）：用于 Apply 的变更判定与失败回退。 */
  const baselineValues = useMemo(() => {
    const map = new Map<string, string>();
    for (const option of options) {
      const value = currentChoiceValue(option);
      if (value !== null) map.set(option.key, value);
    }
    return map;
  }, [options]);

  // 没有合法当前值的字段一律降级为只读：绝不渲染一个「打开就默认第一项」的伪选择器。
  const normalized = useMemo(
    () =>
      options.map((option) =>
        option.availability === "editable" && currentChoiceValue(option) === null
          ? {
              ...option,
              availability: "readOnly" as const,
              choices: [],
              reason: i18n.t("mobile.sessionOptions.readOnlyReason"),
            }
          : option
      ),
    [options]
  );
  const visible = useMemo(
    () => normalized.filter((option) => option.availability !== "unsupported"),
    [normalized]
  );
  const baseEditable = useMemo(
    () => visible.filter((option) => option.availability === "editable"),
    [visible]
  );
  const summary = summarizeOptions(visible);

  /** Sheet 内字段按当前草案重算（provider→model→thought 的可用性联动）。
   *  没有 `optionsForDraft` 的来源直接用已落地投影。 */
  const sheetOptions = useMemo(() => {
    if (optionsForDraft === undefined) return visible;
    return optionsForDraft(draft).filter((option) => option.availability !== "unsupported");
  }, [draft, optionsForDraft, visible]);
  const sheetByKey = useMemo(
    () => new Map(sheetOptions.map((option) => [option.key, option])),
    [sheetOptions]
  );

  const formDisabled = applying || busy || refreshing;

  /** 权威重读返回后重播未动过的字段：宿主当前值从 A 变成 B 时，旧草案 A 必须
   *  换成 B，否则 Apply 会被误当成「用户想改回 A」。用户直接改过的字段（touched）
   *  或草案已不等于打开时基线的字段（关联归约带出）保持用户选择。 */
  useLayoutEffect(() => {
    if (!open) return;
    const previous = baselineAtOpenRef.current;
    if (previous === null) return;
    let changed = false;
    const next = { ...draft };
    for (const option of visible) {
      if (option.availability === "unavailable") continue;
      if (touchedKeysRef.current.has(option.key)) continue;
      const oldValue = previous.get(option.key) ?? null;
      const newValue = currentChoiceValue(option);
      const draftValue = next[option.key];
      const untouched = draftValue === undefined || (oldValue !== null && draftValue === oldValue);
      if (!untouched) continue;
      if (newValue === null) {
        if (draftValue !== undefined) {
          delete next[option.key];
          changed = true;
        }
      } else if (draftValue !== newValue) {
        next[option.key] = newValue;
        changed = true;
      }
    }
    baselineAtOpenRef.current = new Map(baselineValues);
    if (changed) setDraft(next);
  }, [baselineValues, draft, open, visible]);

  const openSheet = (key: string | null, trigger: HTMLElement) => {
    triggerRef.current = trigger;
    touchedKeysRef.current = new Set();
    baselineAtOpenRef.current = new Map(baselineValues);
    setDraft(initialDraft(baseEditable));
    // F09 修复轮 1：最近一次写入结果（失败/未知/已提交待核对）**不随重新打开清空**
    // ——它是手机收起 Sheet 后仍要保留的非操作性状态；下一次 Apply / 重新核对 /
    // 换会话才会覆盖或清掉。
    setPendingWiden(null);
    setFocusKey(key);
    setOpen(true);
    if (onOpen !== undefined) void onOpen();
  };

  const closeSheet = () => {
    const trigger = triggerRef.current;
    setOpen(false);
    setPendingWiden(null);
    touchedKeysRef.current = new Set();
    baselineAtOpenRef.current = null;
    // 关闭即回到触发点：面板卸载不重挂对话，草稿/队列由父层原样保留。
    if (trigger?.isConnected) trigger.focus();
  };

  useEffect(() => {
    if (!open) {
      setKeyboardOffset(0);
      return;
    }
    const viewport = typeof window === "undefined" ? null : (window.visualViewport ?? null);
    if (viewport === null) return;
    const update = () => {
      const offset = Math.max(0, window.innerHeight - viewport.height - viewport.offsetTop);
      setKeyboardOffset(offset);
    };
    update();
    viewport.addEventListener("resize", update);
    viewport.addEventListener("scroll", update);
    return () => {
      viewport.removeEventListener("resize", update);
      viewport.removeEventListener("scroll", update);
    };
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const sheet = sheetRef.current;
    if (sheet === null) return;
    if (focusKey !== null) {
      const select = sheet.querySelector<HTMLElement>(`[data-option-key="${focusKey}"] select`);
      if (select !== null) {
        select.focus();
        return;
      }
    }
    sheet.focus();
  }, [open, focusKey]);

  // 二次确认出现时把焦点移进确认块，键盘用户立即知道需要再次确认。
  useEffect(() => {
    if (pendingWiden !== null) widenRef.current?.focus();
  }, [pendingWiden]);

  useEffect(() => {
    if (!open) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        closeSheet();
        return;
      }
      if (event.key !== "Tab" || sheetRef.current === null) return;
      const candidates = Array.from(
        sheetRef.current.querySelectorAll<HTMLElement>(
          "button:not(:disabled), select, input, textarea, [tabindex]:not([tabindex='-1'])"
        )
      ).filter(
        (element) =>
          !element.hasAttribute("hidden") && element.getAttribute("aria-hidden") !== "true"
      );
      // jsdom 没有布局，getClientRects() 恒空；真实浏览器优先用可见性过滤。
      const laidOut = candidates.filter((element) => element.getClientRects().length > 0);
      const focusables = laidOut.length > 0 ? laidOut : candidates;
      if (focusables.length === 0) return;
      const first = focusables[0];
      const last = focusables[focusables.length - 1];
      const onDialogContainer =
        document.activeElement === sheetRef.current || document.activeElement === widenRef.current;
      if (event.shiftKey && (onDialogContainer || document.activeElement === first)) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first.focus();
      }
    };
    document.addEventListener("keydown", onKeyDown);
    return () => document.removeEventListener("keydown", onKeyDown);
  }, [open]);

  const applyChanges = useCallback(
    async (changes: readonly SessionOptionChange[]) => {
      if (changes.length === 0) return;
      setApplying(true);
      setOutcomes([]);
      setPendingWiden(null);
      const requestSession = sessionId;
      try {
        const result = await onApply(changes);
        if (sessionRef.current !== requestSession) return;
        setOutcomes(result);
        // unknown/failed 一律回到最后已知真实值（不把尝试值伪装成已生效）。
        const needsReset = result.filter(
          (outcome) =>
            !outcome.preserveDraft && (outcome.state === "unknown" || outcome.state === "failed")
        );
        if (needsReset.length > 0) {
          setDraft((previous) => {
            const next = { ...previous };
            for (const outcome of needsReset) {
              const current = baselineValues.get(outcome.key) ?? null;
              if (current !== null) next[outcome.key] = current;
            }
            return next;
          });
        }
        if (result.some((outcome) => outcome.state === "accepted")) {
          setNotice(i18n.t("mobile.sessionOptions.writeAccepted"));
        }
      } catch (error) {
        if (sessionRef.current !== requestSession) return;
        setOutcomes(
          changes.map((change) => ({
            key: change.key,
            state: "failed" as const,
            message: error instanceof Error ? error.message : String(error),
          }))
        );
        setDraft((previous) => {
          const next = { ...previous };
          for (const change of changes) {
            const current = baselineValues.get(change.key) ?? null;
            if (current !== null) next[change.key] = current;
          }
          return next;
        });
      } finally {
        if (sessionRef.current === requestSession) setApplying(false);
      }
    },
    [baselineValues, onApply, sessionId]
  );

  const handleApply = () => {
    const changes = collectChanges(sheetOptions, draft, baselineValues);
    if (changes.length === 0) return;
    const widening = changes.find((change) => {
      const option = sheetByKey.get(change.key);
      return option !== undefined && isWideningValue(option, change.value);
    });
    if (widening !== undefined) {
      // 放宽权限只能经确认块里的按钮放行；重复点底部 Apply 只把焦点送回确认块。
      if (pendingWiden === null) setPendingWiden(widening);
      else widenRef.current?.focus();
      return;
    }
    void applyChanges(changes);
  };

  /** 取消放宽确认：确认块随即卸载，必须先把焦点还给打开它的字段控件，
   *  否则焦点会掉到 body，焦点陷阱失效。 */
  const cancelWiden = () => {
    const key = pendingWiden?.key;
    const fieldControl =
      key === undefined
        ? null
        : sheetRef.current?.querySelector<HTMLElement>(`[data-option-key="${key}"] select`);
    const fallback = sheetRef.current?.querySelector<HTMLElement>(
      '[data-testid="session-options-apply"]'
    );
    (fieldControl ?? fallback ?? null)?.focus();
    setPendingWiden(null);
  };

  const handleRecheck = async () => {
    if (onRecheck === undefined) return;
    setRechecking(true);
    const requestSession = sessionId;
    try {
      const rechecked = await onRecheck();
      // 修复轮 2：重新核对 GET 失败（false）不得清空最近一次状态提示；只有
      // 权威值真的落地（成功）才清。
      if (rechecked === false) return;
      if (sessionRef.current === requestSession) {
        setOutcomes([]);
        setNotice(null);
        onNoticeChange?.(null);
      }
    } catch (error) {
      if (sessionRef.current === requestSession) {
        setOutcomes([
          {
            key: "*",
            state: "failed",
            message: error instanceof Error ? error.message : String(error),
          },
        ]);
      }
    } finally {
      if (sessionRef.current === requestSession) setRechecking(false);
    }
  };

  // F09 修复轮 1：收起 Sheet 后仍要可见的非操作性状态（失败/结果未知优先，
  // 其次「已提交待核对」）。重新打开不清空——由下一次 Apply / 重新核对成功 /
  // 换会话覆盖；父层据此在 status-row 保留提示，不新增第二套操作入口。
  const badOutcome =
    outcomes.find((outcome) => outcome.state === "failed" || outcome.state === "unknown") ??
    (requiresRecheck ? { key: "*", state: "unknown" as const, message: null } : undefined);
  const persistentNotice =
    badOutcome !== undefined
      ? (badOutcome.message ?? i18n.t("mobile.sessionOptions.writeUnknown"))
      : notice;
  useEffect(() => {
    // 只同步「有提示」的状态：首次挂载 / 工具带降级后重建不得用 null 清掉父层
    // 保留的最近一次提示。清空只发生在**显式成功核对**（handleRecheck 直接回调
    // null）或**新写入**（TerminalSessionOptions 在回读前直接上报）时。
    if (persistentNotice !== null) onNoticeChange?.(persistentNotice);
  }, [persistentNotice, onNoticeChange]);

  if (visible.length === 0) return null;

  const changes = collectChanges(sheetOptions, draft, baselineValues);
  const widenOption = pendingWiden === null ? null : (sheetByKey.get(pendingWiden.key) ?? null);
  const hasOutcomes = outcomes.length > 0 || requiresRecheck;
  const acceptedOutcome = outcomes.find((outcome) => outcome.state === "accepted");
  const confirmedOnly = hasOutcomes && outcomes.every((outcome) => outcome.state === "confirmed");

  const sheet = open ? (
    <div
      data-testid="session-options-overlay"
      className="session-options-overlay"
      style={keyboardOffset > 0 ? { paddingBottom: keyboardOffset } : undefined}
      onClick={(event) => {
        if (event.target === event.currentTarget) closeSheet();
      }}
    >
      <div
        ref={sheetRef}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        data-testid="session-options-sheet"
        tabIndex={-1}
        className="session-options-sheet"
      >
        <header className="session-options-head">
          <h2 id={titleId}>{i18n.t("mobile.sessionOptions.title")}</h2>
          <button
            type="button"
            data-testid="session-options-close-icon"
            aria-label={i18n.t("mobile.sessionOptions.cancel")}
            onClick={closeSheet}
            className="session-options-icon-button"
          >
            ×
          </button>
        </header>
        <p data-testid="session-options-identity" className="session-options-identity">
          {toolLabel} · {sessionLabel}
        </p>
        <div className="session-options-fields">
          {sheetOptions.map((option) => {
            const outcome = outcomes.find((item) => item.key === option.key);
            if (option.availability === "editable") {
              const choices = choicesFor?.(option, draft) ?? option.choices;
              const draftValue = draft[option.key];
              const value =
                draftValue !== undefined && choices.some((choice) => choice.value === draftValue)
                  ? draftValue
                  : (choices[0]?.value ?? "");
              return (
                <label
                  key={option.key}
                  data-option-key={option.key}
                  className="session-options-field"
                >
                  <span className="session-options-field-label">{option.label}</span>
                  <select
                    data-testid={`session-option-select-${option.key}`}
                    aria-label={option.label}
                    value={value}
                    disabled={formDisabled}
                    onChange={(event) => {
                      const nextValue = event.target.value;
                      touchedKeysRef.current.add(option.key);
                      setPendingWiden(null);
                      setOutcomes([]);
                      setNotice(null);
                      if (reduceDraft === undefined) {
                        setDraft((previous) => ({ ...previous, [option.key]: nextValue }));
                      } else {
                        const result = reduceDraft(draft, option.key, nextValue);
                        setDraft(result.draft);
                        setNotice(result.notice ?? null);
                      }
                    }}
                  >
                    {choices.map((choice) => (
                      <option key={choice.value} value={choice.value}>
                        {choice.label}
                      </option>
                    ))}
                  </select>
                  <FieldStatus outcome={outcome} />
                </label>
              );
            }
            if (option.availability === "readOnly") {
              return (
                <div
                  key={option.key}
                  data-option-key={option.key}
                  data-testid={`session-option-readonly-${option.key}`}
                  className="session-options-field"
                >
                  <span className="session-options-field-label">{option.label}</span>
                  <span className="session-options-readonly-value">{option.current ?? "—"}</span>
                  <span className="session-options-note">
                    {i18n.t("mobile.sessionOptions.onlyDisplay")}
                    {option.reason ? ` · ${option.reason}` : ""}
                  </span>
                </div>
              );
            }
            return (
              <div
                key={option.key}
                data-option-key={option.key}
                data-testid={`session-option-unavailable-${option.key}`}
                className="session-options-field"
              >
                <span className="session-options-field-label">{option.label}</span>
                <span className="session-options-readonly-value">{option.current ?? "—"}</span>
                <span className="session-options-warning">
                  {option.reason ?? i18n.t("mobile.sessionOptions.unavailable")}
                </span>
              </div>
            );
          })}
          {notice !== null && (
            <p role="status" className="session-options-note">
              {notice}
            </p>
          )}
          {pendingWiden !== null && widenOption !== null && (
            <div
              ref={widenRef}
              role="alertdialog"
              aria-labelledby={widenTitleId}
              data-testid="session-options-widen-confirm"
              tabIndex={-1}
              className="session-options-widen"
            >
              <p id={widenTitleId} className="session-options-warning">
                <AlertTriangle size={14} aria-hidden="true" />
                {i18n.t("mobile.sessionOptions.widenTitle")}
              </p>
              <p className="session-options-note">
                {i18n.t("mobile.sessionOptions.widenBody", {
                  session: sessionLabel,
                  field: widenOption.label,
                  value: choiceLabel(widenOption, pendingWiden.value),
                })}
              </p>
              <div className="session-options-widen-actions">
                <button
                  type="button"
                  data-testid="session-options-widen-confirm-yes"
                  disabled={formDisabled}
                  onClick={() =>
                    void applyChanges(collectChanges(sheetOptions, draft, baselineValues))
                  }
                  className="session-options-primary"
                >
                  {i18n.t("mobile.sessionOptions.widenConfirm")}
                </button>
                <button
                  type="button"
                  data-testid="session-options-widen-confirm-no"
                  onClick={cancelWiden}
                  className="session-options-quiet"
                >
                  {i18n.t("mobile.sessionOptions.widenBack")}
                </button>
              </div>
            </div>
          )}
          {hasOutcomes && (
            <div data-testid="session-options-status" className="session-options-status">
              {badOutcome ? (
                <>
                  <span className="session-options-warning">
                    {badOutcome.state === "unknown"
                      ? i18n.t("mobile.sessionOptions.writeUnknown")
                      : i18n.t("mobile.sessionOptions.writeFailed", {
                          message: badOutcome.message ?? "",
                        })}
                  </span>
                  {onRecheck !== undefined && (
                    <button
                      type="button"
                      data-testid="session-options-recheck"
                      disabled={rechecking || refreshing}
                      onClick={() => void handleRecheck()}
                      className="session-options-quiet"
                    >
                      {i18n.t(
                        rechecking
                          ? "mobile.sessionOptions.rechecking"
                          : "mobile.sessionOptions.recheck"
                      )}
                    </button>
                  )}
                </>
              ) : acceptedOutcome ? (
                <>
                  <span className="session-options-note">
                    {acceptedOutcome.message ?? i18n.t("mobile.sessionOptions.writeAccepted")}
                  </span>
                  {onRecheck !== undefined && (
                    <button
                      type="button"
                      data-testid="session-options-recheck"
                      disabled={rechecking || refreshing}
                      onClick={() => void handleRecheck()}
                      className="session-options-quiet"
                    >
                      {i18n.t(
                        rechecking
                          ? "mobile.sessionOptions.rechecking"
                          : "mobile.sessionOptions.recheck"
                      )}
                    </button>
                  )}
                </>
              ) : confirmedOnly ? (
                <span className="session-options-note">
                  {outcomes[0]?.message ?? i18n.t("mobile.sessionOptions.writeConfirmed")}
                </span>
              ) : null}
            </div>
          )}
        </div>
        <footer className="session-options-foot">
          <button
            type="button"
            data-testid="session-options-cancel"
            onClick={closeSheet}
            className="session-options-quiet"
          >
            {i18n.t("mobile.sessionOptions.cancel")}
          </button>
          <button
            type="button"
            data-testid="session-options-apply"
            disabled={formDisabled || changes.length === 0}
            onClick={handleApply}
            className="session-options-primary"
          >
            {i18n.t(applying ? "mobile.sessionOptions.applying" : "mobile.sessionOptions.apply")}
          </button>
        </footer>
      </div>
    </div>
  ) : null;

  return (
    <div
      data-testid="session-options"
      data-session-options="true"
      className={`session-options ${className ?? ""}`}
    >
      <div data-testid="session-options-wide" className="session-options-wide">
        {visible.map((option) => {
          if (option.availability === "editable") {
            return (
              <button
                key={option.key}
                type="button"
                data-testid={`session-option-trigger-${option.key}`}
                aria-label={i18n.t("mobile.sessionOptions.optionLabel", {
                  label: option.label,
                  value: option.current ?? "",
                })}
                title={`${option.label} · ${option.current ?? ""}`}
                onClick={(event) => openSheet(option.key, event.currentTarget)}
                className="session-options-trigger"
              >
                <small>{option.label}</small>
                <span className="session-options-trigger-value">{option.current}</span>
                <ChevronDown size={12} aria-hidden="true" />
              </button>
            );
          }
          if (option.availability === "readOnly") {
            return (
              <span
                key={option.key}
                data-testid={`session-option-readonly-${option.key}`}
                title={option.reason ?? i18n.t("mobile.sessionOptions.readOnlyReason")}
                className="session-options-readonly"
              >
                {option.label} {option.current ?? "—"} ·{" "}
                {i18n.t("mobile.sessionOptions.onlyDisplay")}
              </span>
            );
          }
          return (
            <span
              key={option.key}
              data-testid={`session-option-unavailable-${option.key}`}
              title={option.reason ?? undefined}
              className="session-options-unavailable"
            >
              <AlertTriangle size={12} aria-hidden="true" />
              <span className="session-options-unavailable-label">
                {option.label} {option.current ?? "—"}
              </span>
              <span className="session-options-unavailable-reason">
                {option.reason ?? i18n.t("mobile.sessionOptions.unavailable")}
              </span>
            </span>
          );
        })}
        {baseEditable.length === 0 && (
          <button
            type="button"
            data-testid="session-options-open"
            aria-label={i18n.t("mobile.sessionOptions.openAria")}
            onClick={(event) => openSheet(null, event.currentTarget)}
            className="session-options-icon-button"
          >
            <SlidersHorizontal size={14} aria-hidden="true" />
          </button>
        )}
      </div>
      <button
        type="button"
        data-testid="session-options-summary"
        aria-label={summary.aria}
        title={summary.aria}
        onClick={(event) => openSheet(null, event.currentTarget)}
        className="session-options-summary"
      >
        <SlidersHorizontal size={14} aria-hidden="true" />
        <span className="session-options-summary-text">{summary.text}</span>
        {summary.widened !== null && (
          <span data-testid="session-options-widened" className="session-options-widened">
            {summary.widened}
          </span>
        )}
        <ChevronDown size={12} aria-hidden="true" />
      </button>
      {open && typeof document !== "undefined" ? createPortal(sheet, document.body) : null}
    </div>
  );
}

/** 一次终端选项 Apply 的总时限（C08）：多步写 + 写前/步间/写后回读共用同一预算。
 *
 * 网络挂起（fetch 永不 settle）时，旧实现会让 Sheet 永久停在「应用中…」且写 owner
 * 永不释放——既不能重新核对，也不能重试。超时后必须进入「结果未知 + 重新核对」
 * 的手动核对态：不静默解锁、不把过期回读当成功。 */
export const TERMINAL_OPTION_APPLY_TIMEOUT_MS = 10_000;

/** Apply 总时限到期的内部信号（只在本模块内转换成 `unknown` 结果）。 */
class SessionOptionApplyTimeoutError extends Error {
  constructor() {
    super("session_option_apply_timeout");
    this.name = "SessionOptionApplyTimeoutError";
  }
}

/** 在剩余预算内等待；超时以 [`SessionOptionApplyTimeoutError`] 拒绝（预算耗尽立即拒绝）。 */
function withinApplyDeadline<T>(promise: Promise<T>, timeoutMs: number): Promise<T> {
  if (timeoutMs <= 0) return Promise.reject(new SessionOptionApplyTimeoutError());
  return new Promise<T>((resolve, reject) => {
    const timer = setTimeout(() => reject(new SessionOptionApplyTimeoutError()), timeoutMs);
    promise.then(
      (value) => {
        clearTimeout(timer);
        resolve(value);
      },
      (error: unknown) => {
        clearTimeout(timer);
        reject(error);
      }
    );
  });
}

/** 最近一次写入结果 → 收起 Sheet 后保留的非操作性提示。
 *  failed/unknown 优先（带具体原因），其次 accepted（已提交待回读）；confirmed
 *  不需要额外提示（摘要已反映新值）。 */
function terminalOutcomeNotice(outcomes: readonly SessionOptionWriteOutcome[]): string | null {
  const bad = outcomes.find((outcome) => outcome.state === "failed" || outcome.state === "unknown");
  if (bad !== undefined) {
    return bad.message ?? i18n.t("mobile.sessionOptions.writeUnknown");
  }
  if (outcomes.some((outcome) => outcome.state === "accepted")) {
    return i18n.t("mobile.sessionOptions.writeAccepted");
  }
  return null;
}

/** 终端来源的选项槽：只读 GET /session-mode，写入只走 sessionModeSwitch。 */
export function TerminalSessionOptions({
  session,
  disabled = false,
  onAvailabilityChange,
  onNoticeChange,
  refreshSignal = 0,
}: {
  session: {
    id: string;
    agentType?: string;
    title?: string | null;
    projectName?: string;
  };
  disabled?: boolean;
  /** F09：工具带可用性上报（父层据此收起旧 ModeBar，保证手机上只有一套会话
   *  选项入口）。只有**所有模式字段都能按用户选择的目标档直接执行/核验**时才是
   *  true；disabled / 无选项 / step（shift+tab 单步）/ 只读 / 当前档未知 = false。
   *  **加载中不裁决**（父层保持初始 false，ModeBar 先在场，收到 true 才隐藏）。
   *  可选参数，缺省零行为变化。 */
  onAvailabilityChange?: (available: boolean) => void;
  /** F09 修复轮 1：最近一次非操作性状态（失败/未知/已提交待核对）透传给父层，
   *  手机收起 Sheet 后仍可在 status-row 看到。 */
  onNoticeChange?: (notice: string | null) => void;
  /** F09 修复轮 5：外部写后读同步信号（旧 ModeBar 成功切档后递增）——变化时
   *  重拉 /session-mode，让摘要/放宽提示跟随权威值。首次挂载不重复请求。 */
  refreshSignal?: number;
}) {
  const [view, setView] = useState<SessionModeView | null>(null);
  const [ready, setReady] = useState(false);
  const [busy, setBusy] = useState(false);
  const busyOwnerRef = useRef<{ id: number; epoch: number } | null>(null);
  const [busyEpoch, setBusyEpoch] = useState<number | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const aliveRef = useRef(true);
  const sessionRef = useRef(session.id);
  /** 读取轮次：打开面板/重新核对可能并发触发 GET，最新一轮胜出（慢的旧响应不得覆盖）。 */
  const readSeqRef = useRef(0);
  /** 刷新轮次：并发 onOpen 时只有最后一轮结束时才撤掉 refreshing。 */
  const refreshSeqRef = useRef(0);
  /** 最近一次非操作性状态（失败/未知/已提交待核对）：工具带卸载/降级后仍由父层
   *  保留，不得因卸载或核对 GET 失败清空。 */
  const lastNoticeRef = useRef<string | null>(null);
  /** 写后读同步信号的上次值（首次挂载不重复请求）。 */
  const lastRefreshSignalRef = useRef(refreshSignal);
  useSyncExternalStore(
    subscribeSessionOptionOperations,
    sessionOptionOperationStoreRevision,
    sessionOptionOperationStoreRevision
  );
  const sharedBusy = isSessionOptionOperationBusy(session.id, TERMINAL_MODE_OPERATION_CHANNEL);
  const sharedOperationRevision = sessionOptionOperationRevision(
    session.id,
    TERMINAL_MODE_OPERATION_CHANNEL
  );
  const lastSharedReadRevisionRef = useRef(sharedOperationRevision);

  useLayoutEffect(() => {
    sessionRef.current = session.id;
  }, [session.id]);

  const load = useCallback(
    async (keepOnError = false): Promise<boolean> => {
      const seq = ++readSeqRef.current;
      const epochAtStart = currentPairingEpoch();
      const ticket = beginSessionOptionRead(session.id, TERMINAL_MODE_OPERATION_CHANNEL);
      let applied = false;
      try {
        const next = await fetchSessionMode(session.id);
        if (
          aliveRef.current &&
          sessionRef.current === session.id &&
          isPairingEpochCurrent(epochAtStart) &&
          seq === readSeqRef.current &&
          shouldAcceptSessionOptionRead(ticket)
        ) {
          setView(next);
          // F09 修复轮 4：GET 成功 ≠ 核对成功。HTTP 200 但重投影后字段 current
          // 仍为 null（模式未知/无机制/空结构）说明权威值没落地，返回 false，
          // 让 handleRecheck 保留既有会话级提示，不用「200」假清。
          const projected = projectTerminalModeOptions(next, {
            questionPending: next.questionPending,
          });
          const requiredFields = sessionOptionRecheckFields(
            session.id,
            TERMINAL_MODE_OPERATION_CHANNEL
          );
          applied =
            projected.length > 0 &&
            projected.every((option) => option.current !== null) &&
            requiredFields.every((key) =>
              projected.some((option) => option.key === key && option.current !== null)
            );
        }
      } catch {
        if (
          aliveRef.current &&
          sessionRef.current === session.id &&
          isPairingEpochCurrent(epochAtStart) &&
          seq === readSeqRef.current
        ) {
          // 刷新失败保留上一次可用视图；只有首次加载失败才隐藏（避免面板被临时断网关掉）。
          if (!keepOnError) setView(null);
        }
      } finally {
        if (
          aliveRef.current &&
          sessionRef.current === session.id &&
          isPairingEpochCurrent(epochAtStart) &&
          seq === readSeqRef.current
        ) {
          setReady(true);
        }
      }
      return applied;
    },
    [session.id]
  );

  /** 打开面板/重新核对触发的权威重读：期间 Apply 必须不可用，防止用旧草案覆盖宿主新值。
   *  返回值 = 本轮 GET 是否真的落地（false：失败/过期响应）——重新核对据此决定
   *  是否清空既有状态提示（失败不得清空）。 */
  const refreshOptions = useCallback(async (): Promise<boolean> => {
    const seq = ++refreshSeqRef.current;
    if (aliveRef.current) setRefreshing(true);
    try {
      return await load(true);
    } finally {
      if (aliveRef.current && refreshSeqRef.current === seq) setRefreshing(false);
    }
  }, [load]);

  // 另一入口完成写后，按 operation revision 做一次有序回读。开始写时不读；
  // owner 自己的 handleApply 已在下面直接回读并推进本 ref，故不会重复刷新。
  useEffect(() => {
    if (lastSharedReadRevisionRef.current === sharedOperationRevision || sharedBusy || disabled)
      return;
    lastSharedReadRevisionRef.current = sharedOperationRevision;
    void refreshOptions();
  }, [sharedOperationRevision, sharedBusy, disabled, refreshOptions]);

  const recheckOptions = useCallback(async (): Promise<boolean> => {
    const epoch = currentPairingEpoch();
    if (isSessionOptionOperationBusy(session.id, TERMINAL_MODE_OPERATION_CHANNEL)) return false;
    const revision = sessionOptionRecheckRevision(session.id, TERMINAL_MODE_OPERATION_CHANNEL);
    const operationRevision = sessionOptionOperationRevision(
      session.id,
      TERMINAL_MODE_OPERATION_CHANNEL
    );
    const confirmed = await refreshOptions();
    if (
      confirmed &&
      isPairingEpochCurrent(epoch) &&
      !isSessionOptionOperationBusy(session.id, TERMINAL_MODE_OPERATION_CHANNEL) &&
      sessionOptionOperationRevision(session.id, TERMINAL_MODE_OPERATION_CHANNEL) ===
        operationRevision
    ) {
      setSessionOptionNeedsRecheck(
        session.id,
        TERMINAL_MODE_OPERATION_CHANNEL,
        epoch,
        false,
        revision
      );
      return !sessionOptionNeedsRecheck(session.id, TERMINAL_MODE_OPERATION_CHANNEL);
    }
    return false;
  }, [refreshOptions, session.id]);

  /** 打开 Sheet 的权威重读（结果由 Slot 的 refreshing 状态呈现，调用方不关心成败）。 */
  const handleOpen = useCallback(() => {
    void refreshOptions();
  }, [refreshOptions]);

  useEffect(() => {
    aliveRef.current = true;
    setReady(false);
    setView(null);
    if (disabled) {
      setReady(true);
      return () => {
        aliveRef.current = false;
      };
    }
    void load();
    return () => {
      aliveRef.current = false;
    };
  }, [disabled, load]);

  // F09 修复轮 5：旧条成功切档后，会话级 sync signal 递增 → 工具带重拉权威值
  // （摘要/放宽提示跟随实际权限）；首次挂载不重复请求，失败保留当前视图。
  useEffect(() => {
    if (lastRefreshSignalRef.current === refreshSignal) return;
    lastRefreshSignalRef.current = refreshSignal;
    if (disabled) return;
    void load(true);
  }, [refreshSignal, disabled, load]);

  const options = projectTerminalModeOptions(view, {
    questionPending: view?.questionPending,
  });

  // F09 修复轮 1（Blocker）：step 组（claude/opencode 的 shift+tab 单步、以及无
  // groups 的 shiftTab 兼容载荷）**不能**被渲染成「选目标档」下拉——写入端只发
  // 一次 shift+tab，目标档参数不参与按键构造，选「计划」可能实际切到反向档。
  // 修复轮 2：`layout="toggle"`（codex 模式组）是**翻转**而非目标档直达，同样
  // 不可替代；`layout="picker"` 是官方直选（屏读菜单数字直达），保留资格。
  // 同理，只读/当前档未知/被问答阻断的字段也不能替代旧条。故只有「没有 step 组、
  // 没有 toggle 组且所有字段都可编辑（已知当前档 + 至少两个可选目标）」才视为
  // 可替代；其余一律返回 null，让旧 ModeBar 成为唯一入口。
  const projectable =
    view !== null && view.switchKind !== "unsupported" && view.structure !== "none";
  const modeGroupsForView = view !== null && projectable ? modeGroups(view) : [];
  const hasStepGroup = modeGroupsForView.some((group) => group.step);
  const hasToggleGroup = modeGroupsForView.some((group) => group.layout === "toggle");
  const allDirectEditable =
    options.length > 0 && options.every((option) => option.availability === "editable");
  const substitutable = projectable && !hasStepGroup && !hasToggleGroup && allDirectEditable;

  /** 上报最近一次非操作性状态（同一值去重由父层负责）。 */
  const reportNotice = useCallback(
    (notice: string | null) => {
      lastNoticeRef.current = notice;
      onNoticeChange?.(notice);
    },
    [onNoticeChange]
  );

  // 可用性上报：disabled 立即算不可用；普通加载中（ready=false）不裁决——父层
  // 初始 false 已让 ModeBar 在场，只有收到 true 才隐藏（避免空窗）。
  // 降级（回读变只读/step/toggle/无选项）时**先上报已保留的 notice，再上报 false**
  // ——保证旧条回场的同时提示不丢；同一 notice 重报不构成变更。
  // 用 layout effect 而非 passive effect：父层收到 true 后同一提交内同步重渲染，
  // 在浏览器绘制前收起旧 ModeBar，避免「摘要已出、旧条未收」的一帧双入口。
  const available = !disabled && ready && substitutable;
  useLayoutEffect(() => {
    if (!disabled && !ready) return;
    if (!available && lastNoticeRef.current !== null) {
      reportNotice(lastNoticeRef.current);
    }
    onAvailabilityChange?.(available);
  }, [available, disabled, ready, onAvailabilityChange, reportNotice]);

  if (disabled || !ready || !substitutable) return null;

  const sessionLabel = session.title ?? session.projectName ?? session.id;
  const toolLabel = getAgentLabel(session.agentType ?? view?.tool ?? "");

  const handleApply = async (
    changes: readonly SessionOptionChange[]
  ): Promise<readonly SessionOptionWriteOutcome[]> => {
    const requestSession = session.id;
    const pairingEpochAtStart = currentPairingEpoch();
    if (sessionOptionNeedsRecheck(requestSession, TERMINAL_MODE_OPERATION_CHANNEL)) {
      return changes.map((change) => ({
        key: change.key,
        state: "failed" as const,
        message: i18n.t("mobile.sessionOptions.writeNotSubmitted"),
        preserveDraft: true,
      }));
    }
    const operation = beginSessionOptionOperation(requestSession, TERMINAL_MODE_OPERATION_CHANNEL);
    if (operation === null) {
      return changes.map((change) => ({
        key: change.key,
        state: "failed" as const,
        message: i18n.t("mobile.sessionOptions.actionBusy"),
      }));
    }
    busyOwnerRef.current = { id: operation.id, epoch: pairingEpochAtStart };
    setBusyEpoch(pairingEpochAtStart);
    setBusy(true);
    const outcomes: SessionOptionWriteOutcome[] = [];
    // C08：整次 Apply（写前读 + 全部步 + 步间读 + 写后读）共用一个总时限。挂起的
    // fetch 不得让 Sheet 永久「应用中…」或让写 owner 永不释放：预算耗尽即转为
    // 「结果未知 + 重新核对」，此时任何后续落地的旧 GET 都不再参与结算。
    const applyDeadlineAt = Date.now() + TERMINAL_OPTION_APPLY_TIMEOUT_MS;
    const bounded = <T,>(promise: Promise<T>): Promise<T> =>
      withinApplyDeadline(promise, Math.max(0, applyDeadlineAt - Date.now()));
    try {
      // **C08 / R10**：发第一个写之前先**权威重读**一次，用重读结果做组合基线。
      //
      // 旧实现直接用内存里的 `view`（最近一次 GET/投影）拼请求：面板打开期间若
      // 宿主侧已被别的入口改动（ModeBar / 另一标签页 / 终端手改），本次写会以
      // **旧基线 + 新目标**拼出一个组合，并且循环里每个 change 各自 POST 一次，
      // 中途失败后后续 change 仍沿同一旧 `view` 继续。
      //
      // 无法重读时没有可信写前基线，保留编辑并要求用户核对。
      let baseline: SessionModeView;
      try {
        baseline = await bounded(fetchSessionMode(requestSession));
      } catch (error) {
        if (!isPairingEpochCurrent(pairingEpochAtStart)) return [];
        lastSharedReadRevisionRef.current = operation.revision;
        // 读超时 = 结果未知（可能已在途），不是「明确未提交」：登记待核对锁，
        // 让用户拿到显式的「重新核对」入口，而不是被当成可重试的普通失败。
        const timedOut = error instanceof SessionOptionApplyTimeoutError;
        if (timedOut) {
          setSessionOptionNeedsRecheck(
            requestSession,
            TERMINAL_MODE_OPERATION_CHANNEL,
            pairingEpochAtStart,
            true,
            undefined,
            changes.map((change) => change.key)
          );
        }
        const failed = changes.map((change) => ({
          key: change.key,
          state: timedOut ? ("unknown" as const) : ("failed" as const),
          message: timedOut
            ? i18n.t("mobile.sessionOptions.writeUnknown")
            : terminalModeErrorText(error),
          preserveDraft: true,
        }));
        if (aliveRef.current && sessionRef.current === requestSession) {
          reportNotice(terminalOutcomeNotice(failed));
        }
        return failed;
      }
      if (!isPairingEpochCurrent(pairingEpochAtStart)) return [];
      const hasConflict = changes.some((change) => {
        const original = view?.groups?.find((group) => group.id === change.key);
        const current = baseline.groups?.find((group) => group.id === change.key);
        return (
          !original || !current || original.current === null || original.current !== current.current
        );
      });
      if (hasConflict) {
        setSessionOptionNeedsRecheck(
          requestSession,
          TERMINAL_MODE_OPERATION_CHANNEL,
          pairingEpochAtStart,
          true,
          undefined,
          changes.map((change) => change.key)
        );
        lastSharedReadRevisionRef.current = operation.revision;
        return changes.map((change) => ({
          key: change.key,
          state: "failed" as const,
          message: i18n.t("mobile.sessionOptions.writeNotSubmitted"),
          preserveDraft: true,
        }));
      }
      let pendingReadRevision: number | undefined;
      for (const [index, change] of changes.entries()) {
        if (!isPairingEpochCurrent(pairingEpochAtStart)) return [];
        const group = (baseline?.groups ?? []).find(
          (candidate: ModeGroupView) => candidate.id === change.key
        );
        if (group === undefined) {
          outcomes.push({
            key: change.key,
            state: "failed",
            message: i18n.t("mobile.mode.noMechanism"),
          });
          break;
        }
        try {
          if (Date.now() >= applyDeadlineAt) throw new SessionOptionApplyTimeoutError();
          const result = await bounded(
            sessionModeSwitch(requestSession, change.value as MamMode, group.id)
          );
          if (!isPairingEpochCurrent(pairingEpochAtStart)) return [];
          if (result.status === "key_sent" && !result.verified) {
            setSessionOptionNeedsRecheck(
              requestSession,
              TERMINAL_MODE_OPERATION_CHANNEL,
              pairingEpochAtStart,
              true,
              undefined,
              changes.map((change) => change.key)
            );
            pendingReadRevision = sessionOptionRecheckRevision(
              requestSession,
              TERMINAL_MODE_OPERATION_CHANNEL
            );
          }
          if (!aliveRef.current || sessionRef.current !== requestSession) return [];
          if (result.status === "key_sent") {
            outcomes.push({
              key: change.key,
              state: result.verified ? "confirmed" : "accepted",
              message:
                result.hint ??
                i18n.t(result.verified ? "mobile.mode.switched" : "mobile.mode.sentVerifyHint"),
            });
          } else {
            outcomes.push({
              key: change.key,
              state: "failed",
              message: formatInvokeError(result.error, i18n.t),
            });
            break;
          }
          if (index < changes.length - 1) {
            try {
              const next = await bounded(fetchSessionMode(requestSession));
              if (!isPairingEpochCurrent(pairingEpochAtStart)) return [];
              const observed = next.groups?.find((candidate) => candidate.id === change.key);
              if (!aliveRef.current || sessionRef.current !== requestSession) {
                if (observed?.current !== change.value) {
                  setSessionOptionNeedsRecheck(
                    requestSession,
                    TERMINAL_MODE_OPERATION_CHANNEL,
                    pairingEpochAtStart,
                    true,
                    undefined,
                    changes.map((change) => change.key)
                  );
                }
                return [];
              }
              if (observed?.current !== change.value) {
                setSessionOptionNeedsRecheck(
                  requestSession,
                  TERMINAL_MODE_OPERATION_CHANNEL,
                  pairingEpochAtStart,
                  true,
                  undefined,
                  changes.map((change) => change.key)
                );
                outcomes[outcomes.length - 1] = {
                  key: change.key,
                  state: "unknown",
                  message: i18n.t("mobile.sessionOptions.writeUnknown"),
                  preserveDraft: true,
                };
                break;
              }
              outcomes[outcomes.length - 1] = {
                key: change.key,
                state: "confirmed",
                message: i18n.t("mobile.sessionOptions.writeConfirmed"),
              };
              if (pendingReadRevision !== undefined) {
                setSessionOptionNeedsRecheck(
                  requestSession,
                  TERMINAL_MODE_OPERATION_CHANNEL,
                  pairingEpochAtStart,
                  false,
                  pendingReadRevision
                );
                pendingReadRevision = undefined;
              }
              const remainingConflict = changes.slice(index + 1).some((remaining) => {
                const before = baseline.groups?.find((candidate) => candidate.id === remaining.key);
                const after = next.groups?.find((candidate) => candidate.id === remaining.key);
                return (
                  !before || !after || before.current === null || before.current !== after.current
                );
              });
              baseline = next;
              if (remainingConflict) {
                setSessionOptionNeedsRecheck(
                  requestSession,
                  TERMINAL_MODE_OPERATION_CHANNEL,
                  pairingEpochAtStart,
                  true,
                  undefined,
                  changes.map((change) => change.key)
                );
                break;
              }
            } catch {
              if (!isPairingEpochCurrent(pairingEpochAtStart)) return [];
              setSessionOptionNeedsRecheck(
                requestSession,
                TERMINAL_MODE_OPERATION_CHANNEL,
                pairingEpochAtStart,
                true,
                undefined,
                changes.map((change) => change.key)
              );
              outcomes[outcomes.length - 1] = {
                key: change.key,
                state: "unknown",
                message: i18n.t("mobile.sessionOptions.writeUnknown"),
                preserveDraft: true,
              };
              break;
            }
          }
        } catch (error) {
          const state = classifyTerminalModeWriteError(error);
          if (state === "unknown")
            setSessionOptionNeedsRecheck(
              requestSession,
              TERMINAL_MODE_OPERATION_CHANNEL,
              pairingEpochAtStart,
              true,
              undefined,
              changes.map((change) => change.key)
            );
          if (!aliveRef.current || sessionRef.current !== requestSession) return [];
          outcomes.push({
            key: change.key,
            state,
            // 预算到期 = 结果未知：用与「未验证回读」一致的冻结文案，不外泄内部错误串。
            message:
              error instanceof SessionOptionApplyTimeoutError
                ? i18n.t("mobile.sessionOptions.writeUnknown")
                : terminalModeErrorText(error),
            preserveDraft: state === "unknown",
          });
          break;
        }
      }
      const attempted = new Set(outcomes.map((outcome) => outcome.key));
      for (const change of changes) {
        if (!attempted.has(change.key)) {
          outcomes.push({
            key: change.key,
            state: "failed",
            message: i18n.t("mobile.sessionOptions.writeNotSubmitted"),
            preserveDraft: true,
          });
        }
      }
      // C08：总预算已耗尽（后续步骤/回读都会被立即拒绝）→ 明确收口为「结果未知」，
      // 登记待核对锁并停止后续写。绝不静默解锁、绝不把未回读的步当成已生效。
      if (Date.now() >= applyDeadlineAt) {
        setSessionOptionNeedsRecheck(
          requestSession,
          TERMINAL_MODE_OPERATION_CHANNEL,
          pairingEpochAtStart,
          true,
          undefined,
          changes.map((change) => change.key)
        );
        for (const outcome of outcomes) {
          if (outcome.state === "accepted") {
            outcome.state = "unknown";
            outcome.message = i18n.t("mobile.sessionOptions.writeUnknown");
          }
        }
        outcomes.push({
          key: "*",
          state: "unknown",
          message: i18n.t("mobile.sessionOptions.writeUnknown"),
          preserveDraft: true,
        });
      }
      // F09 修复轮 2：**先落会话级 notice，再做回读**——回读若降级（step/toggle/
      // 只读/无选项）会让工具带当场返回 null，Slot 内的 outcome 来不及上报；
      // 提示必须先送出，否则「已提交/失败」在收起/降级后丢失。
      if (
        aliveRef.current &&
        sessionRef.current === requestSession &&
        isPairingEpochCurrent(pairingEpochAtStart)
      ) {
        reportNotice(terminalOutcomeNotice(outcomes));
      }
      // 回读证实：只有 GET 真的读到新值才会更新摘要；失败保留原视图。
      if (
        aliveRef.current &&
        sessionRef.current === requestSession &&
        outcomes.some((outcome) => outcome.state === "confirmed" || outcome.state === "accepted")
      ) {
        try {
          const ticket = beginSessionOptionRead(
            requestSession,
            TERMINAL_MODE_OPERATION_CHANNEL,
            operation
          );
          const next = await bounded(fetchSessionMode(requestSession));
          if (!isPairingEpochCurrent(pairingEpochAtStart)) return [];
          if (pendingReadRevision !== undefined) {
            const accepted = [...outcomes]
              .reverse()
              .find((outcome) => outcome.state === "accepted");
            const target = changes.find((change) => change.key === accepted?.key);
            const observed = next.groups?.find((candidate) => candidate.id === target?.key);
            const requiredFields = sessionOptionRecheckFields(
              requestSession,
              TERMINAL_MODE_OPERATION_CHANNEL
            );
            // **C08 降级回读**：回读载荷出现 step/toggle 结构（或 groups 缺失）时
            // 说明这是通用终端的降级视图，不能作为设置已确认的权威证据；只接受
            // 与提交时同结构的直接可编辑组。否则保留「已提交，等待回读核对」。
            const degraded =
              !next.groups ||
              next.groups.some((group) => group.step === true || group.layout === "toggle");
            const covered = requiredFields.every((key) =>
              next.groups?.some((group) => group.id === key && group.current !== null)
            );
            if (
              !degraded &&
              target &&
              observed?.current === target.value &&
              covered &&
              shouldAcceptSessionOptionRead(ticket)
            ) {
              setSessionOptionNeedsRecheck(
                requestSession,
                TERMINAL_MODE_OPERATION_CHANNEL,
                pairingEpochAtStart,
                false,
                pendingReadRevision
              );
              const outcomeIndex = outcomes.findIndex((outcome) => outcome === accepted);
              if (outcomeIndex >= 0)
                outcomes[outcomeIndex] = {
                  key: target.key,
                  state: "confirmed",
                  message: i18n.t("mobile.sessionOptions.writeConfirmed"),
                };
            }
          }
          if (
            aliveRef.current &&
            sessionRef.current === requestSession &&
            isPairingEpochCurrent(pairingEpochAtStart) &&
            shouldAcceptSessionOptionRead(ticket)
          ) {
            setView(next);
          }
        } catch (error) {
          if (
            error instanceof SessionOptionApplyTimeoutError &&
            isPairingEpochCurrent(pairingEpochAtStart)
          ) {
            setSessionOptionNeedsRecheck(
              requestSession,
              TERMINAL_MODE_OPERATION_CHANNEL,
              pairingEpochAtStart,
              true,
              undefined,
              changes.map((change) => change.key)
            );
            const last = outcomes[outcomes.length - 1];
            if (last) {
              last.state = "unknown";
              last.message = i18n.t("mobile.sessionOptions.writeUnknown");
              last.preserveDraft = true;
            }
          }
        }
      }
      if (!isPairingEpochCurrent(pairingEpochAtStart)) return [];
      if (aliveRef.current && sessionRef.current === requestSession)
        reportNotice(terminalOutcomeNotice(outcomes));
      lastSharedReadRevisionRef.current = operation.revision;
      return outcomes;
    } finally {
      finishSessionOptionOperation(operation);
      if (busyOwnerRef.current?.id === operation.id) {
        busyOwnerRef.current = null;
        if (aliveRef.current) setBusyEpoch(null);
        if (aliveRef.current && sessionRef.current === requestSession) setBusy(false);
      }
    }
  };

  return (
    <SessionOptionsSlot
      sessionId={session.id}
      toolLabel={toolLabel}
      sessionLabel={sessionLabel}
      options={options}
      busy={(busy && busyEpoch === currentPairingEpoch()) || sharedBusy}
      refreshing={refreshing}
      requiresRecheck={sessionOptionNeedsRecheck(session.id, TERMINAL_MODE_OPERATION_CHANNEL)}
      onApply={handleApply}
      onRecheck={recheckOptions}
      onOpen={handleOpen}
      onNoticeChange={reportNotice}
      className="composer-session-options"
    />
  );
}

/**
 * 终端模式写入异常的确定度（T08 fix 1）：
 * - 网络层（status=null）/ 5xx / 无法识别的 4xx：按键**可能已经送达** → `unknown`；
 * - 后端明确拒绝（no_session / no_mechanism / blocked_by_dialog / blocked_by_question /
 *   app_form_pending）：`failed`。
 * 只有明确拒绝才显示「修改失败」，未知态必须显示「结果未知」并提供重新核对。
 */
export function classifyTerminalModeWriteError(error: unknown): "failed" | "unknown" {
  if (error instanceof ApiError) {
    if (error.status === null || error.status >= 500) return "unknown";
    if (error.status >= 400) {
      const code = error.data?.error;
      if (
        code === "no_session" ||
        code === "no_mechanism" ||
        code === "blocked_by_dialog" ||
        code === "blocked_by_question" ||
        code === "app_form_pending"
      ) {
        return "failed";
      }
      return "unknown";
    }
    return "unknown";
  }
  return "unknown";
}

/** 终端模式写入失败的本地化文案（与 ModeBar 同一套冻结码语义）。 */
function terminalModeErrorText(error: unknown): string {
  if (error instanceof ApiError) {
    if (error.status === 404 && error.data?.error === "no_session") {
      return i18n.t("mobile.mode.sessionEnded");
    }
    if (error.status === 409 && error.data?.error === "no_mechanism") {
      return i18n.t("mobile.mode.noMechanism");
    }
    if (error.status === 409 && error.data?.error === "blocked_by_dialog") {
      return typeof error.data?.reason === "string"
        ? error.data.reason
        : i18n.t("mobile.mode.blockedByDialog");
    }
    if (error.status === 409 && error.data?.error === "blocked_by_question") {
      return typeof error.data?.reason === "string"
        ? error.data.reason
        : i18n.t("mobile.mode.blockedByQuestion");
    }
    if (error.status === 409 && error.data?.error === "app_form_pending") {
      return appFormPendingCopy(error);
    }
    return formatInvokeError(error.message, i18n.t);
  }
  return String(error);
}
