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
  classifyTerminalModeWriteError,
  explicitZeroWriteCode,
  appFormPendingCopy,
  macosReadOnlyCopy,
  currentConfirmedHostId,
  fetchSessionMode,
  sessionModeSwitch,
  modeRecheckPolicy,
  modeRecheckSatisfied,
  isAuthoritativeModeObservation,
  subscribeIdentityRevision,
  currentIdentityRevision,
  type MamMode,
  type ModeRecheckPolicy,
  type ModeGroupView,
  type SessionModeTargetIdentity,
  type SessionModeView,
} from "./api";
import { currentPairingEpoch, isPairingEpochCurrent } from "./pairing-epoch";
import {
  TERMINAL_MODE_OPERATION_CHANNEL,
  beginSessionOptionOperation,
  beginSessionOptionRead,
  finishSessionOptionOperation,
  isSessionOptionOperationBusy,
  isSessionOptionOperationOwner,
  replaceSessionOptionPending,
  sessionOptionOperationRevision,
  sessionOptionOperationStoreRevision,
  sessionOptionNeedsRecheck,
  sessionOptionPendingTargetKeys,
  sessionOptionRecheckRevision,
  sessionOptionRecheckFields,
  sessionOptionRecheckPolicy,
  sessionOptionRecheckTargets,
  sessionOptionRecheckRelativeFrom,
  sessionOptionTargetKey,
  setSessionOptionNeedsRecheck,
  settleField,
  shouldAcceptSessionOptionRead,
  subscribeSessionOptionOperations,
  type SessionOptionFieldSettlement,
  type SessionOptionReadTicket,
  type SessionOptionSettlementTarget,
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
  /** 终端来源：`current` 的证据来源（`screen`=实时屏读；`memory`=上次切换记忆；
   *  `null`=未知；缺省=旧载荷未区分，按屏读对待）。ZCode 投影不带本字段。 */
  source?: "screen" | "memory" | "null";
  /** 控件形态（UI-3）：`select`（默认，目标档直达）/ `toggle`（两态翻转）/
   *  `step`（shift+tab 单步，动作目标是「下一档」而不是某个指定档）。
   *  形态描述的是**真实写入语义**，不是外观偏好：step 不能伪装成目标档下拉。 */
  control?: "select" | "toggle" | "step";
  stepFrom?: string;
  stepTarget?: string;
  stepTargetLabel?: string;
  /** C1：仅已登记的未知档动作可为 true。直达动作不依赖起始档；相对动作必须
   *  已证不会扩权。其它字段不得借未知当前值获得写入口。 */
  allowUnknownCurrent?: boolean;
  /** C2：已证当前值是合法只读 legacy 值（如 ZCode edit），但不是可写目标；
   *  仍允许用户显式选择 choices 中的合法目标。 */
  allowLegacyCurrent?: boolean;
}

export interface SessionOptionChange {
  key: string;
  value: string;
  stepFrom?: string;
  stepConfirmed?: boolean;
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
  /** Task 13：模式降级提示 + 手动重读（仍有可编辑字段时留在正常 Sheet 内，
   *  不另起一条工具带入口）。重读由调用方走 C08 冻结目标/代际/读票/锁校验。 */
  modeDegraded?: {
    kind: "unsupported" | "evidenceMissing";
  };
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

/** C1 的未知档写资格必须按真实动作收窄，不能由 `step` 外观或工具相似性推导。 */
function allowsUnknownTerminalAction(
  view: SessionModeView,
  group: ModeGroupView,
  control: SessionOption["control"],
  choices: readonly SessionOptionChoice[]
): boolean {
  if (group.id !== "mode" || group.current !== null) return false;
  if (control === "step") {
    // OpenCode 只有 Build/Plan 模式轴；Kimi 旧结构的一步动作也只在模式轴登记。
    // 即使载荷漂移出权限词/完全信任档，也立即撤回未知态写资格。
    // 后端同口径：step 组允许「相对动作 + 有界回读」（不推算目标档）。
    return (
      (view.tool === "opencode" || view.tool === "kimi") &&
      choices.length > 0 &&
      choices.every(
        (choice) => choice.value !== "bypass" && !/完全信任|永不询问|完全访问/.test(choice.label)
      )
    );
  }
  // toggle 组：codex 的权限 toggle 与模式 toggle 若其选项集合不含任何扩权档
  // （bypass/完全信任），允许一次未知档的相对动作；含扩权档一律拒绝。
  if (control === "toggle") {
    return (
      choices.length > 0 &&
      choices.every(
        (choice) => choice.value !== "bypass" && !/完全信任|永不询问|完全访问/.test(choice.label)
      )
    );
  }
  // `/plan on` 是明确目标而非相对切换：当前未知不会改变其字面目标，也不打权限菜单。
  return (
    view.tool === "kimi" &&
    control === "select" &&
    choices.some((choice) => choice.value === "plan")
  );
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
  const options = projectTerminalGroups(view, context);
  if (view.tool === "kimi" && view.kimiSettings) {
    const { model, thinking } = view.kimiSettings;
    for (const [key, label, current] of [
      ["kimi.model", i18n.t("mobile.zcodeControl.modelAria"), model],
      ["kimi.thinking", i18n.t("mobile.zcodeControl.thoughtAria"), thinking],
    ] as const) {
      options.push({
        key,
        label,
        current,
        availability: "readOnly",
        source: "screen",
        choices: [],
        control: "select",
      });
    }
  }
  return options;
}

function projectTerminalGroups(
  view: SessionModeView,
  context: NonNullable<Parameters<typeof projectTerminalModeOptions>[1]>
): SessionOption[] {
  const groups = modeGroups(view);
  if (view.writeSupported === false) {
    return groups.map((group) => ({
      key: group.id,
      label: group.label,
      current:
        group.currentLabel ??
        group.tiers.find((tier) => tier.mode === group.current)?.label ??
        null,
      availability: "readOnly" as const,
      choices: [],
      source: group.currentSource,
      control: group.step
        ? ("step" as const)
        : group.layout === "toggle"
          ? ("toggle" as const)
          : ("select" as const),
      reason: context.readOnlyReason ?? i18n.t("mobile.errors.macosInteractionReadOnly"),
    }));
  }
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
    const terminalInputReason = group.tiers.some(
      (tier) => tier.reason === "terminal_input_required"
    )
      ? i18n.t(
          view.tool === "kimi"
            ? "mobile.sessionOptions.kimiTerminalOnly"
            : "mobile.question.terminalInputRequired"
        )
      : undefined;
    const source = group.currentSource;
    /** 真实写入语义：step = 下一档单步；toggle = 两态翻转；其余按目标档直达。 */
    const control: SessionOption["control"] = group.step
      ? "step"
      : group.layout === "toggle"
        ? "toggle"
        : "select";
    // step 组：已知当前值沿用一次相对切换。未知值只放开 C1 登记的安全模式轴；
    // Claude 环含完全信任，绝不能仅凭 `step` 标签从未知态盲按。
    if (control === "step") {
      const allowUnknown = allowsUnknownTerminalAction(view, group, control, choices);
      if (
        (blockedReason !== null && blockedReason !== undefined) ||
        (current === null && !allowUnknown)
      ) {
        return {
          key: group.id,
          label: group.label,
          current,
          availability: "unavailable",
          choices: [],
          source,
          control,
          reason: blockedReason ?? i18n.t("mobile.mode.unknownHint"),
        };
      }
      return {
        key: group.id,
        label: group.label,
        current,
        availability: "editable",
        choices: [],
        source,
        control,
        ...(view.tool === "claude" && group.current !== null
          ? {
              stepFrom: group.current,
              stepTarget: (
                {
                  default: "acceptEdits",
                  acceptEdits: "plan",
                  plan: "bypass",
                  bypass: "default",
                } as Record<string, string>
              )[group.current],
              stepTargetLabel: group.tiers.find(
                (tier) =>
                  tier.mode ===
                  (
                    {
                      default: "acceptEdits",
                      acceptEdits: "plan",
                      plan: "bypass",
                      bypass: "default",
                    } as Record<string, string>
                  )[group.current!]
              )?.label,
            }
          : {}),
        allowUnknownCurrent: allowUnknown,
        reason: current === null ? i18n.t("mobile.mode.unknownHint") : undefined,
      };
    }
    // toggle 也是相对动作，不是确定目标。没有 C1 登记的未知态资格时保持只读/不可用，
    // 不能用「两态」外观推断下一步不会扩权。
    if (control === "toggle") {
      const allowUnknownToggle = allowsUnknownTerminalAction(view, group, control, choices);
      if (
        (blockedReason !== null && blockedReason !== undefined) ||
        (current === null && !allowUnknownToggle)
      ) {
        return {
          key: group.id,
          label: group.label,
          current,
          availability: "unavailable",
          choices: current === null ? [] : choices,
          source,
          control,
          reason: blockedReason ?? i18n.t("mobile.mode.unknownHint"),
        };
      }
      if (choices.length === 0) {
        return {
          key: group.id,
          label: group.label,
          current,
          availability: "readOnly",
          choices: [],
          source,
          control,
          reason:
            terminalInputReason ??
            context.readOnlyReason ??
            i18n.t("mobile.sessionOptions.readOnlyReason"),
        };
      }
      return {
        key: group.id,
        label: group.label,
        current,
        availability: "editable",
        choices,
        source,
        control,
        reason: current === null ? i18n.t("mobile.mode.unknownHint") : undefined,
      };
    }
    if (group.current === null || current === null) {
      const allowUnknown = allowsUnknownTerminalAction(view, group, control, choices);
      if (allowUnknown && (blockedReason === null || blockedReason === undefined)) {
        return {
          key: group.id,
          label: group.label,
          current: null,
          availability: "editable",
          choices,
          source,
          control,
          allowUnknownCurrent: true,
          reason: i18n.t("mobile.mode.unknownHint"),
        };
      }
      return {
        key: group.id,
        label: group.label,
        current: null,
        availability: "unavailable",
        choices: allowUnknown ? choices : [],
        source,
        control,
        reason: blockedReason ?? terminalInputReason ?? i18n.t("mobile.mode.unknownHint"),
      };
    }
    if (blockedReason !== null && blockedReason !== undefined) {
      return {
        key: group.id,
        label: group.label,
        current,
        availability: "unavailable",
        choices,
        source,
        control,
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
        source,
        control,
        reason:
          terminalInputReason ??
          context.readOnlyReason ??
          i18n.t("mobile.sessionOptions.readOnlyReason"),
      };
    }
    return {
      key: group.id,
      label: group.label,
      current,
      availability: "editable",
      choices,
      source,
      control,
    };
  });
}

/**
 * 终端回读值是否可作为**本次写**的权威证据（C08 / I5）——实现已收敛到
 * `api.ts`（ModeBar / SessionOptions 共用同一判据）；此处重导出保持既有导入面。
 */
export { isAuthoritativeModeObservation } from "./api";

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
        allowLegacyCurrent: effectiveMode === "edit",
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
    if (value !== null) {
      draft[option.key] = value;
    } else if (option.allowUnknownCurrent === true || option.allowLegacyCurrent === true) {
      // 只有 C1/C2 明确登记的动作用首个合法目标初始化草案；普通未知字段仍无伪默认值。
      const first = option.choices[0]?.value;
      if (first !== undefined) draft[option.key] = first;
    }
  }
  return draft;
}

interface SummaryView {
  text: string;
  aria: string;
  widened: string | null;
}

function summarizeOptions(options: readonly SessionOption[]): SummaryView {
  const byKey = new Map(options.map((option) => [option.key, option]));
  // 摘要顺序：提供方 → 模型 → 思考强度 → 协作模式 → 模式/权限 → 其余。
  // 不省略提供方与常规模式（设计 §9.1：窄栏摘要允许换行，不能把字段删掉或
  // 单行截断）；长值由 CSS 换行，完整值仍在 aria 名与面板内可读。
  const preferredKeys = [
    ZCODE_OPTION_KEYS.provider,
    ZCODE_OPTION_KEYS.model,
    ZCODE_OPTION_KEYS.thought,
    ZCODE_OPTION_KEYS.collaboration,
    "mode",
    "permission",
  ];
  const widenedOption = options.find((option) => isWidenedCurrent(option));
  const ariaParts: string[] = [];
  const textParts: string[] = [];
  const used = new Set<string>();
  const add = (option: SessionOption | undefined, labelCurrent: boolean) => {
    if (option === undefined || used.has(option.key)) return;
    if (option.current === null) return;
    used.add(option.key);
    ariaParts.push(`${option.label} ${option.current}`);
    if (option === widenedOption) return;
    textParts.push(labelCurrent ? `${option.label} ${option.current}` : option.current);
  };
  for (const key of preferredKeys) add(byKey.get(key), false);
  for (const option of options) add(option, true);
  const widened =
    widenedOption === undefined || widenedOption.current === null
      ? null
      : `${widenedOption.label}: ${widenedOption.current}`;
  const ariaSummary = ariaParts.join(", ");
  return {
    text: textParts.join(" · ") || (widened ? "" : i18n.t("mobile.sessionOptions.summaryFallback")),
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
    // 未知不是失败：中性说明 +「重新核对」。**优先展示 outcome.message**——
    // 第十一轮复审 Important 2：已写阶段（草稿已写/菜单已开/最终键已发）与
    // 复位警告必须对该字段可见，不能被通用文案吞掉。
    return (
      <span data-field-state="unknown" className="text-[11px] text-[var(--mut)]">
        {outcome.message ?? i18n.t("mobile.sessionOptions.writeUnknown")}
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
  modeDegraded,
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

  // 没有合法当前值的目标档下拉默认降级；只有投影明确登记的 C1 未知动作或
  // C2 legacy 当前值可以保留合法目标选择器。step/toggle 资格已在投影侧收窄。
  const normalized = useMemo(
    () =>
      options.map((option) =>
        option.availability === "editable" &&
        option.control !== "step" &&
        option.control !== "toggle" &&
        option.allowUnknownCurrent !== true &&
        option.allowLegacyCurrent !== true &&
        currentChoiceValue(option) === null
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

  // 成功核对后当前重读按钮会被移除（降级态让位给可编辑字段）；浏览器会把焦点
  // 丢到 body。保持在打开的 Sheet 内，避免键盘用户丢失上下文。
  useEffect(() => {
    if (!open) return;
    const sheet = sheetRef.current;
    if (sheet === null) return;
    const active = document.activeElement;
    // 只在焦点真的掉到 body（按钮被移除）时收回；关闭回焦到摘要后不要抢焦点。
    // 复审轮 4：仅有 outcome 的重读按钮消失时 fields/degraded 都可能不变 → 用
    // recheck 完成的状态变化作为额外依赖，确保 effect 重跑并收回焦点。
    if (active === document.body) sheet.focus();
  }, [open, sheetOptions.length, modeDegraded, rechecking, requiresRecheck, outcomes.length]);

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

  /** 复审轮 4：动作闸门用同步 ref——按钮本体与兼容包装同一次点击会冒泡触发
   *  两次 handler，state 更新是异步的，只有 ref 能当场拒绝第二次 GET。 */
  const recheckGuardRef = useRef(false);
  const handleRecheck = async () => {
    if (onRecheck === undefined) return;
    if (rechecking || refreshing || recheckGuardRef.current) return;
    recheckGuardRef.current = true;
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
        // 复审轮 5：仅在焦点仍停在「即将被移除的重读按钮」或已掉到 body 时
        // 收回 Sheet；等待期间用户已 Tab 到「取消」等其它控件则不抢焦点。
        const active = document.activeElement;
        const sheet = sheetRef.current;
        if (
          sheet !== null &&
          (active === document.body ||
            (active instanceof HTMLElement && active.dataset.testid === "session-options-recheck"))
        ) {
          sheet.focus();
        }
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
      recheckGuardRef.current = false;
    }
  };

  // F09 修复轮 1：收起 Sheet 后仍要可见的非操作性状态（失败/结果未知优先，
  // 其次「已提交待核对」）。重新打开不清空——由下一次 Apply / 重新核对成功 /
  // 换会话覆盖；父层据此在 status-row 保留提示，不新增第二套操作入口。
  const badOutcome =
    outcomes.find((outcome) => outcome.state === "failed" || outcome.state === "unknown") ??
    (!applying && requiresRecheck
      ? { key: "*", state: "unknown" as const, message: null }
      : undefined);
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

  // 空投影 + 模式降级：仍走本组件的 Sheet 壳（aria 名称、打开聚焦、Tab 约束、
  // Escape 与关闭回焦全复用），不另造一个没有键盘管理的弹层。
  if (visible.length === 0 && modeDegraded === undefined) return null;

  const changes = collectChanges(sheetOptions, draft, baselineValues);
  const widenOption = pendingWiden === null ? null : (sheetByKey.get(pendingWiden.key) ?? null);
  const hasOutcomes = outcomes.length > 0 || requiresRecheck;
  const acceptedOutcome = outcomes.find((outcome) => outcome.state === "accepted");
  // 空 outcomes 不得因 `every([]) === true` 被当成「全部已生效」（Apply 在途时
  // 只有 requiresRecheck，没有逐字段结论）。
  const confirmedOnly =
    outcomes.length > 0 && outcomes.every((outcome) => outcome.state === "confirmed");

  /** 字段编辑（select/toggle 共用）：用户动作清掉上一轮回执与放宽确认。 */
  const setFieldValue = (key: string, nextValue: string) => {
    touchedKeysRef.current.add(key);
    setPendingWiden(null);
    setOutcomes([]);
    setNotice(null);
    if (reduceDraft === undefined) {
      setDraft((previous) => ({ ...previous, [key]: nextValue }));
    } else {
      const result = reduceDraft(draft, key, nextValue);
      setDraft(result.draft);
      setNotice(result.notice ?? null);
    }
  };

  /** step 组的真实动作：不选目标档，直接向终端发一次「下一档」。 */
  const runStepAction = (option: SessionOption) => {
    if (formDisabled) return;
    setOutcomes([]);
    setNotice(null);
    const change: SessionOptionChange = {
      key: option.key,
      value: option.stepTarget ?? "default",
      stepFrom: option.stepFrom,
    };
    if (change.value === "bypass" && change.stepFrom) {
      setPendingWiden(change);
      return;
    }
    void applyChanges([change]);
  };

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
            if (option.availability === "editable" && option.control === "step") {
              // step：动作语义 = 向终端发一次 shift+tab（下一档），目标档不参与
              // 按键构造。渲染成「切换模式」按钮而不是目标档下拉，避免选「计划」
              // 实际反向切档的操作丢失。
              return (
                <div
                  key={option.key}
                  data-option-key={option.key}
                  data-control="step"
                  className="session-options-field"
                >
                  <span className="session-options-field-label">{option.label}</span>
                  <span className="session-options-readonly-value">{option.current ?? "—"}</span>
                  {option.reason !== undefined && (
                    <span className="session-options-note">{option.reason}</span>
                  )}
                  <button
                    type="button"
                    data-testid={`session-option-step-${option.key}`}
                    disabled={formDisabled}
                    onClick={() => runStepAction(option)}
                    className="session-options-action"
                  >
                    {i18n.t("mobile.mode.switchNext")}
                  </button>
                  <FieldStatus outcome={outcome} />
                </div>
              );
            }
            if (option.availability === "editable" && option.control === "toggle") {
              const choices = choicesFor?.(option, draft) ?? option.choices;
              const draftValue = draft[option.key];
              const currentValue = currentChoiceValue(option);
              return (
                <div
                  key={option.key}
                  data-option-key={option.key}
                  data-control="toggle"
                  className="session-options-field"
                >
                  <span className="session-options-field-label">{option.label}</span>
                  <div
                    role="radiogroup"
                    aria-label={option.label}
                    className="session-options-toggle"
                  >
                    {choices.map((choice) => {
                      const checked = draftValue === choice.value;
                      return (
                        <button
                          key={choice.value}
                          type="button"
                          role="radio"
                          aria-checked={checked}
                          data-testid={`session-option-toggle-${option.key}-${choice.value}`}
                          data-current={currentValue === choice.value ? "true" : "false"}
                          disabled={formDisabled}
                          onClick={() => setFieldValue(option.key, choice.value)}
                          className="session-options-toggle-choice"
                        >
                          {choice.label}
                        </button>
                      );
                    })}
                  </div>
                  {option.reason !== undefined && (
                    <span className="session-options-note">{option.reason}</span>
                  )}
                  <FieldStatus outcome={outcome} />
                </div>
              );
            }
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
                    onChange={(event) => setFieldValue(option.key, event.target.value)}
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
                title={option.reason ?? undefined}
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
          {modeDegraded !== undefined && (
            <>
              <p
                data-testid="session-options-mode-degraded-hint"
                role="status"
                className="session-options-warning"
              >
                {i18n.t(
                  modeDegraded.kind === "unsupported"
                    ? "mobile.mode.unsupportedHint"
                    : "mobile.mode.evidenceMissingHint"
                )}
              </p>
              {/* 单一重读入口：与「结果未知」态共用 handleRecheck（成功统一清
                  outcomes + 提示，失败保锁）。复审轮 5：handler 只挂在真实按钮上——
                  外层 span 仅保留兼容 testid 标记，不带 onClick；按钮可用时点包装
                  的空白区不得触发 GET。 */}
              <span data-testid="session-options-mode-recheck">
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
              </span>
            </>
          )}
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
                  field: pendingWiden.stepFrom
                    ? `${widenOption.label}（${widenOption.current ?? pendingWiden.stepFrom}）`
                    : widenOption.label,
                  value: pendingWiden.stepFrom
                    ? (widenOption.stepTargetLabel ?? pendingWiden.value)
                    : choiceLabel(widenOption, pendingWiden.value),
                })}
              </p>
              <div className="session-options-widen-actions">
                <button
                  type="button"
                  data-testid="session-options-widen-confirm-yes"
                  disabled={formDisabled}
                  onClick={() =>
                    void applyChanges(
                      pendingWiden.stepFrom
                        ? [{ ...pendingWiden, stepConfirmed: true }]
                        : collectChanges(sheetOptions, draft, baselineValues)
                    )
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
                      ? (badOutcome.message ?? i18n.t("mobile.sessionOptions.writeUnknown"))
                      : i18n.t("mobile.sessionOptions.writeFailed", {
                          message: badOutcome.message ?? "",
                        })}
                  </span>
                  {onRecheck !== undefined &&
                    modeDegraded === undefined &&
                    (badOutcome.state === "unknown" || requiresRecheck) && (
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
                  {onRecheck !== undefined && modeDegraded === undefined && (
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
      data-degraded-kind={modeDegraded?.kind}
      className={`session-options ${className ?? ""}`}
    >
      {/* UI-3：所有宽度只有**一个**触发器——实际会话配置摘要。宽/窄字段入口
          （逐字段按钮、只读/未知标签、无编辑项时的图标钮）全部收进同一个 Sheet；
          摘要允许换行，不省略提供方/模型/模式，也不做单行截断。 */}
      <button
        type="button"
        data-testid="session-options-summary"
        aria-label={summary.aria}
        title={summary.aria}
        onClick={(event) => openSheet(null, event.currentTarget)}
        className="session-options-summary composer-summary"
      >
        <SlidersHorizontal size={14} aria-hidden="true" />
        <span className="session-options-summary-text">
          {summary.text}
          {summary.text && summary.widened && " "}
          {summary.widened !== null && (
            <span data-testid="session-options-widened" className="session-options-widened">
              {summary.widened}
            </span>
          )}
        </span>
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

/** 显式核对时冻结的身份与目标（T13 复审轮 2）：请求、响应验收、字段核验与解锁
 *  共用同一份快照；同 SID 换工具/换 PID/换宿主时迟到响应不得落视图、不得解锁。 */
interface RecheckFrozen {
  identity: SessionModeTargetIdentity;
  targetKey: string;
  revision: number | undefined;
  fields: readonly string[];
  targets: Readonly<Record<string, string>>;
  relativeFrom: Readonly<Record<string, string | null>>;
  policy?: ModeRecheckPolicy | "legacy";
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
    /** 来源已有的实例证据（扫描快照 pid）：随冻结身份下发，后端据此拒绝
     *  「同 SID 但已是另一个进程实例」的迟到写。 */
    pid?: number;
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
  /** 读取轮次**按目标身份分键**：同一目标的并发 GET 最新一轮胜出；不同目标各走
   *  自己的序列，旧目标的迟到回调绝不能递增/作废新目标的读序。 */
  const readSeqByTarget = useRef(new Map<string, number>());
  /** 在途读门：每次 GET 独立持有一个门；身份切换只把「旧目标」的门标记作废，
   *  迟到回调据此只丢弃自身，不触碰当前目标的视图或读序。复审轮 8：门同时
   *  保存响应受理所需的全部判据（目标键/读序/配对代际/身份/读票），让「已有
   *  有效 GET 在途」的去重与响应落地共用同一口径。 */
  const readGates = useRef(
    new Set<{
      key: string;
      seq: number;
      stale: boolean;
      epoch: number;
      identity: SessionModeTargetIdentity;
      ticket: SessionOptionReadTicket;
    }>()
  );
  const readIdentityKey = useCallback(
    (identity: SessionModeTargetIdentity): string =>
      `${identity.expectedHostId}|${identity.agentType}|${identity.expectedPid ?? ""}`,
    []
  );
  const currentIdentityKey = useCallback(
    (): string =>
      `${currentConfirmedHostId()}|${sessionMetaRef.current.agentType}|${
        sessionMetaRef.current.pid ?? ""
      }`,
    []
  );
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
  /** 冻结身份的会话侧字段（id/工具/实例 pid）：随 props 同步，供每次读写现取。 */
  const sessionMetaRef = useRef({
    id: session.id,
    agentType: session.agentType ?? "",
    pid: session.pid,
  });

  /** 冻结身份的会话侧字段在 props 变化时同步；身份漂移的主动失效/重读由下方
   *  identity-switch effect 处理（需在 load 定义注册后运行）。 */
  useLayoutEffect(() => {
    sessionRef.current = session.id;
    sessionMetaRef.current = {
      id: session.id,
      agentType: session.agentType ?? "",
      pid: session.pid,
    };
  }, [session.id, session.agentType, session.pid]);

  /** 本次终端配置读写的冻结目标身份（宿主要求已确认；工具来自会话本身；
   *  实例证据 = 来源 pid）。主机未确认时仍显式下发空串——后端 fail-closed，
   *  绝不回落到「只带 SID」的旧口径。 */
  const requestIdentity = useCallback(
    (): SessionModeTargetIdentity => ({
      expectedHostId: currentConfirmedHostId(),
      agentType: sessionMetaRef.current.agentType,
      expectedPid: sessionMetaRef.current.pid,
    }),
    []
  );

  /** 未决写的目标键（工具+实例；配对代际已在存储键内）。重挂/新入口共用。 */
  const pendingTargetKey = useCallback(
    () =>
      sessionOptionTargetKey({
        agentType: sessionMetaRef.current.agentType,
        pid: sessionMetaRef.current.pid,
      }),
    []
  );

  const identityRevision = useSyncExternalStore(
    subscribeIdentityRevision,
    currentIdentityRevision,
    currentIdentityRevision
  );
  /** 复审轮 8：一条在途读是否仍可落地——响应受理与补读去重共用这一判据：
   *  目标读序最新、配对代际未变、身份未漂移、会话/组件仍在、读票仍可受理。 */
  const gateCanLand = useCallback(
    (gate: {
      key: string;
      seq: number;
      stale: boolean;
      epoch: number;
      identity: SessionModeTargetIdentity;
      ticket: SessionOptionReadTicket;
    }): boolean =>
      !gate.stale &&
      aliveRef.current &&
      sessionRef.current === session.id &&
      isPairingEpochCurrent(gate.epoch) &&
      gate.seq === (readSeqByTarget.current.get(gate.key) ?? 0) &&
      sessionMetaRef.current.agentType === gate.identity.agentType &&
      sessionMetaRef.current.pid === gate.identity.expectedPid &&
      currentConfirmedHostId() === gate.identity.expectedHostId &&
      shouldAcceptSessionOptionRead(gate.ticket),
    [session.id]
  );
  const load = useCallback(
    async (keepOnError = false, frozen?: RecheckFrozen): Promise<boolean> => {
      const epochAtStart = currentPairingEpoch();
      // **所有 GET（挂载/开窗/写后回读/手动核对）都在发起时冻结身份**。
      // 手动核对额外冻结目标键/字段/锁版本；其余 GET 只冻结身份用于响应验收。
      // 同 SID 换工具/PID/宿主后迟到的旧响应不得落到新实例视图，也不得解锁。
      const identityAtRequest = requestIdentity();
      const identity = frozen?.identity ?? identityAtRequest;
      const key = readIdentityKey(identity);
      const seq = (readSeqByTarget.current.get(key) ?? 0) + 1;
      readSeqByTarget.current.set(key, seq);
      // 复审轮 7：同一目标的新读一旦发出就推进读序，此前同目标的在途门按响应
      // 受理判据（seq 必须等于最新）已不可能落地。同步标记 stale，让「已有有效
      // GET 在途」的去重与响应受理共用同一有效性口径——否则已失效的旧门会挡住
      // 后续必要的身份补读。
      for (const previous of readGates.current) {
        if (previous.key === key) previous.stale = true;
      }
      const targetKey = frozen?.targetKey ?? pendingTargetKey();
      const ticket = beginSessionOptionRead(session.id, TERMINAL_MODE_OPERATION_CHANNEL);
      const gate = { key, seq, stale: false, epoch: epochAtStart, identity, ticket };
      readGates.current.add(gate);
      let applied = false;
      /** 本轮结果是否仍可落地：与补读去重共用 gateCanLand（会话/配对代际/
       *  目标读序/身份/读票/未 stale 全量判据）。 */
      const current = () => gateCanLand(gate);
      try {
        const next = await fetchSessionMode(session.id, identity);
        // 复审轮 4：过期回调只丢弃自身结果——不递增读序、不清当前视图、
        // 不作废新目标正在进行的读。身份变化时的主动失效由 identity-switch effect 完成。
        if (!current()) return false;
        if (shouldAcceptSessionOptionRead(ticket)) {
          setView(next);
          // F09 修复轮 4：GET 成功 ≠ 核对成功。HTTP 200 但重投影后字段 current
          // 仍为 null（模式未知/无机制/空结构）说明权威值没落地，返回 false，
          // 让 handleRecheck 保留既有会话级提示，不用「200」假清。
          const projected = projectTerminalModeOptions(next, {
            questionPending: next.questionPending,
          });
          // 冻结的待核对目标贯穿验收：不拿换实例后当前键去读字段（那会把 A 的
          // 迟到响应当成 B 的无锁事实，误解锁 A）。
          const requiredFields =
            frozen?.fields ??
            sessionOptionRecheckFields(session.id, TERMINAL_MODE_OPERATION_CHANNEL, targetKey);
          const targets =
            frozen?.targets ??
            sessionOptionRecheckTargets(session.id, TERMINAL_MODE_OPERATION_CHANNEL, targetKey);
          const relativeFrom =
            frozen?.relativeFrom ??
            sessionOptionRecheckRelativeFrom(
              session.id,
              TERMINAL_MODE_OPERATION_CHANNEL,
              targetKey
            );
          // **C08 / I5**：显式核对的判据必须逐字段比对**本次未决目标**，且来源
          // 只能是屏读（`memory` = 上次切换、`null` = 未知都不是本次写的证据）。
          // 只判断「读到了某个非空值」会把旧值/记忆值当成功并错误解锁。
          // **三种核对策略与 ModeBar 共用同一判据**（`modeRecheckSatisfied`）：
          // uncommitted 读到权威原档即可恢复；committed 须命中目标档；unknown
          // 无基线时不能仅凭旧档解锁。
          const policy =
            frozen?.policy ??
            sessionOptionRecheckPolicy(session.id, TERMINAL_MODE_OPERATION_CHANNEL, targetKey);
          applied =
            projected.length > 0 &&
            projected.every((option) => option.current !== null) &&
            requiredFields.every((key) => {
              const group = next.groups?.find((candidate) => candidate.id === key);
              if (group !== undefined) {
                if (!isAuthoritativeModeObservation(group.currentSource)) return false;
                return modeRecheckSatisfied(policy, group.current, targets[key], relativeFrom[key]);
              }
              const option = projected.find((candidate) => candidate.key === key);
              if (
                option === undefined ||
                option.current === null ||
                !isAuthoritativeModeObservation(option.source)
              ) {
                return false;
              }
              // `SessionOption.current` 是宿主屏显标签；锁里记的是 wire 值
              // （plan/default/...），必须经候选表反解后再逐字段比对。
              const currentValue = currentChoiceValue(option);
              if (currentValue === null) return false;
              return modeRecheckSatisfied(policy, currentValue, targets[key], relativeFrom[key]);
            });
        }
      } catch {
        if (current()) {
          // 刷新失败保留上一次可用视图；只有首次加载失败才隐藏（避免面板被临时断网关掉）。
          if (!keepOnError) setView(null);
        }
      } finally {
        readGates.current.delete(gate);
        if (current()) setReady(true);
      }
      return applied;
    },
    [session.id, requestIdentity, pendingTargetKey, readIdentityKey, gateCanLand]
  );

  /** 复审轮 5：合并「身份切换主动失效」与「宿主/工具登记晚到补读」为同一条路径——
   *  一次宿主身份变化只发一次新目标 GET。拆成两条时同一轮会各发一次，第二次立刻
   *  推进同一目标的读序，第一次的有效结果会被第二次的失败/挂起吞掉。
   *  - 目标身份（宿主|工具|pid）变化：旧目标在途门标记 stale（迟到回调只丢弃自身），
   *    清视图，随后按新目标重读一次；
   *  - 身份版本变化但目标键未变（工具登记晚到）：视图仍空时补读一次；
   *  - 其余 revision 抖动（同身份、视图已建立）不重复拉取。 */
  const identityKeyRef = useRef(currentIdentityKey());
  const lastIdentityRevisionRef = useRef(identityRevision);
  useEffect(() => {
    const nextKey = currentIdentityKey();
    const previousKey = identityKeyRef.current;
    if (nextKey !== previousKey) {
      identityKeyRef.current = nextKey;
      lastIdentityRevisionRef.current = identityRevision;
      for (const gate of readGates.current) {
        if (gate.key !== nextKey) gate.stale = true;
      }
      if (aliveRef.current && sessionRef.current === session.id) setView(null);
      if (!disabled) void load(true);
      return;
    }
    if (lastIdentityRevisionRef.current === identityRevision) return;
    lastIdentityRevisionRef.current = identityRevision;
    if (disabled || view !== null) return;
    // 复审轮 6/8：目标键未变时，无关会话的登记也会递增全局 identityRevision。
    // 当前目标已有**仍可落地**的 GET 在途时不得再发第二次——那会推进读序，让
    // 首读的有效结果被丢弃。去重与响应受理共用 gateCanLand（读序/配对代际/
    // 身份/读票/未 stale），被 owner 或换代作废的在途读不再挡必要补读。
    if ([...readGates.current].some((gate) => gate.key === nextKey && gateCanLand(gate))) {
      return;
    }
    void load(true);
    // 稳定函数引用不会随身份变化触发；必须显式列出身份字段及 host 版本。
  }, [
    session.agentType,
    session.pid,
    session.id,
    currentIdentityKey,
    disabled,
    load,
    identityRevision,
    view,
    gateCanLand,
  ]);

  /** 打开面板/重新核对触发的权威重读：期间 Apply 必须不可用，防止用旧草案覆盖宿主新值。
   *  返回值 = 本轮 GET 是否真的落地（false：失败/过期响应）——重新核对据此决定
   *  是否清空既有状态提示（失败不得清空）。 */
  const refreshOptions = useCallback(
    async (frozen?: RecheckFrozen): Promise<boolean> => {
      const seq = ++refreshSeqRef.current;
      if (aliveRef.current) setRefreshing(true);
      try {
        return await load(true, frozen);
      } finally {
        if (aliveRef.current && refreshSeqRef.current === seq) setRefreshing(false);
      }
    },
    [load]
  );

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
    // **T13 复审轮 2**：身份、目标键、待核对字段/目标、revision 一次性冻结，
    // 请求与响应验收共用；晚到的同 SID 换实例响应拿旧 revision 也清不了锁。
    const frozen: RecheckFrozen = {
      identity: requestIdentity(),
      targetKey: pendingTargetKey(),
      revision: sessionOptionRecheckRevision(
        session.id,
        TERMINAL_MODE_OPERATION_CHANNEL,
        pendingTargetKey()
      ),
      fields: sessionOptionRecheckFields(
        session.id,
        TERMINAL_MODE_OPERATION_CHANNEL,
        pendingTargetKey()
      ),
      targets: sessionOptionRecheckTargets(
        session.id,
        TERMINAL_MODE_OPERATION_CHANNEL,
        pendingTargetKey()
      ),
      relativeFrom: sessionOptionRecheckRelativeFrom(
        session.id,
        TERMINAL_MODE_OPERATION_CHANNEL,
        pendingTargetKey()
      ),
      policy: sessionOptionRecheckPolicy(
        session.id,
        TERMINAL_MODE_OPERATION_CHANNEL,
        pendingTargetKey()
      ),
    };
    if (isSessionOptionOperationBusy(session.id, TERMINAL_MODE_OPERATION_CHANNEL)) return false;
    const operationRevision = sessionOptionOperationRevision(
      session.id,
      TERMINAL_MODE_OPERATION_CHANNEL
    );
    const confirmed = await refreshOptions(frozen);
    if (
      confirmed &&
      isPairingEpochCurrent(epoch) &&
      // 解锁前再次确认身份未漂移（响应在途期间可能已换 PID）。
      sessionMetaRef.current.agentType === frozen.identity.agentType &&
      sessionMetaRef.current.pid === frozen.identity.expectedPid &&
      currentConfirmedHostId() === frozen.identity.expectedHostId &&
      !isSessionOptionOperationBusy(session.id, TERMINAL_MODE_OPERATION_CHANNEL) &&
      sessionOptionOperationRevision(session.id, TERMINAL_MODE_OPERATION_CHANNEL) ===
        operationRevision
    ) {
      setSessionOptionNeedsRecheck(
        session.id,
        TERMINAL_MODE_OPERATION_CHANNEL,
        epoch,
        false,
        frozen.revision,
        [],
        {},
        frozen.targetKey
      );
      return !sessionOptionNeedsRecheck(
        session.id,
        TERMINAL_MODE_OPERATION_CHANNEL,
        frozen.targetKey
      );
    }
    return false;
  }, [refreshOptions, requestIdentity, pendingTargetKey, session.id]);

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

  // UI-3：唯一入口 = 同一个 Sheet。step/toggle 按真实动作语义在 Sheet 内呈现
  // （step = 单步按钮，toggle = 两态切换）；只读/未知字段只在 Sheet 内如实展示，
  // **不得**因为它们存在就把整个 Sheet 判死、把入口退回旧 ModeBar（那会造成
  // 双入口，且已验证字段也一起失去入口）。
  const projectable =
    view !== null && view.switchKind !== "unsupported" && view.structure !== "none";
  const available = !disabled && ready && projectable && options.length > 0;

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
  // 无选项（读取失败/无机制）时**先上报已保留的 notice，再上报 false**——旧条
  // 回场的同时提示不丢；同一 notice 重报不构成变更。
  // 用 layout effect 而非 passive effect：父层收到 true 后同一提交内同步重渲染，
  // 在浏览器绘制前收起旧 ModeBar，避免「摘要已出、旧条未收」的一帧双入口。
  useLayoutEffect(() => {
    if (!disabled && !ready) return;
    if (!available && lastNoticeRef.current !== null) {
      reportNotice(lastNoticeRef.current);
    }
    onAvailabilityChange?.(available);
  }, [available, disabled, ready, onAvailabilityChange, reportNotice]);

  // Task 13 复审：真实会话页只挂本入口（不挂旧 ModeBar）。unsupported / 暂时缺证
  // 时投影为空，不能让 Sheet 整体隐藏——须给说明 + 手动重读入口（沿用 C08 的
  // recheckOptions：冻结目标、配对代际、读票、写忙态与 revision 校验全在内）。
  const degradedKind: "unsupported" | "evidenceMissing" | null =
    !disabled && ready && view !== null
      ? view.switchKind === "unsupported" || view.structure === "none"
        ? "unsupported"
        : view.current === null && modeGroups(view).every((group) => group.current === null)
          ? "evidenceMissing"
          : null
      : null;
  if (disabled || !ready || (degradedKind === null && (!projectable || options.length === 0)))
    return null;

  const sessionLabel = session.title ?? session.projectName ?? session.id;
  const toolLabel = getAgentLabel(session.agentType ?? view?.tool ?? "");

  const handleApply = async (
    changes: readonly SessionOptionChange[]
  ): Promise<readonly SessionOptionWriteOutcome[]> => {
    const requestSession = session.id;
    const pairingEpochAtStart = currentPairingEpoch();
    // **C08 / T06：整次 Apply 的冻结目标身份。**
    //
    // 首读、每次写、步间读、末读与每次 POST 前的复核都使用同一份身份；会话切到
    // 另一个工具/另一个进程实例（同 SID）或换主机后，旧 Apply 不得再写——即使
    // 组件仍挂载（props 变化）或旧 GET 迟到。
    const identityAtStart = requestIdentity();
    /** 未决写按「工具+实例」分键：同 SID 换工具/resume 不继承旧锁，也不清旧锁。 */
    const applyTargetKey = sessionOptionTargetKey({
      agentType: identityAtStart.agentType,
      pid: identityAtStart.expectedPid,
    });
    // 任何配置入口先查同一写锁（按冻结目标）。未决时不得用新 Apply 覆盖原动作。
    if (
      sessionOptionNeedsRecheck(requestSession, TERMINAL_MODE_OPERATION_CHANNEL, applyTargetKey)
    ) {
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
    /** 目标是否仍是发起时的实例（会话/工具/pid/配对代际/已确认主机全部一致）。 */
    const targetStillCurrent = (): boolean =>
      isPairingEpochCurrent(pairingEpochAtStart) &&
      sessionRef.current === requestSession &&
      sessionMetaRef.current.agentType === identityAtStart.agentType &&
      sessionMetaRef.current.pid === identityAtStart.expectedPid &&
      currentConfirmedHostId() === identityAtStart.expectedHostId;
    /** 整批单 owner：owner 已在别处被清理/顶掉时，后续 POST 一律停止（零写）。 */
    const ownerStillCurrent = (): boolean =>
      isSessionOptionOperationOwner(operation) && targetStillCurrent();
    // C08：整次 Apply（写前读 + 全部步 + 步间读 + 写后读）共用一个总时限。挂起的
    // fetch 不得让 Sheet 永久「应用中…」或让写 owner 永不释放：预算耗尽即转为
    // 「结果未知 + 重新核对」，此时任何后续落地的旧 GET 都不再参与结算。
    const applyDeadlineAt = Date.now() + TERMINAL_OPTION_APPLY_TIMEOUT_MS;
    const bounded = <T,>(promise: Promise<T>): Promise<T> =>
      withinApplyDeadline(promise, Math.max(0, applyDeadlineAt - Date.now()));
    // **C08 / I5：一次 Apply 由同一个 operation 拥有，逐字段结算。**
    //
    // 每个字段独立持有「提交值 + 写回执 + 有效关联回读 + 结论」：同批其它字段的失败
    // 不得把已独立核实的字段牵连成 unknown；任何一项证据对不上原目标（会话 / 代际 /
    // 配对代际）或对不上提交值，该字段只能是 unknown，绝不 confirmed。
    const target: SessionOptionSettlementTarget = {
      sessionId: requestSession,
      generation: pairingEpochAtStart,
      pairingEpoch: pairingEpochAtStart,
    };
    /** 结算时刻的目标身份：任一维度已不是发起时的目标 → null（证据不再归属本次）。 */
    const settlementTarget = (): SessionOptionSettlementTarget | null =>
      targetStillCurrent()
        ? {
            sessionId: requestSession,
            generation: pairingEpochAtStart,
            pairingEpoch: currentPairingEpoch(),
          }
        : null;
    type FieldRecord = {
      key: string;
      submitted: string;
      /** 相对动作的 submitted 只是旧 wire 占位，不是预测目标；确认只取回读实际值。 */
      relative: boolean;
      /** 写前权威档：未知起手允许读到任一实际档；已知起手必须观察到不同档。 */
      relativeFrom: string | null;
      /** 是否真的发出过写请求（POST 可能已在途；网络失败也算）。未发出的字段
       *  不存在「可能已写」，显式核对不需要拿它比对目标。 */
      attempted: boolean;
      /** 写回执：none=未发出；key_sent=已投递；failed=明确拒绝（零写）。 */
      write: "none" | "key_sent" | "failed";
      verified: boolean;
      /** 与本次操作关联的权威回读读到的值（null=回读成功但无该字段/无读能力）。 */
      observed?: string | null;
      readConfirmed: boolean;
      /** **未提交阶段的上锁**（draft/menu_open/selected）：只要求核对到权威
       *  原档，不要求命中目标档——否则尚未提交的切换永远等不到目标档 = 死锁。 */
      precommitLock?: boolean;
      /** **本字段的核对策略**（与 ModeBar 共用的三态）。逐字段保存：同批不同
       *  字段可能停在不同阶段（A 未提交、B 已提交）；从未赋值 = 写入尝试后
       *  状态未知 → 结算时按 unknown 处理（不回落 legacy）。 */
      recheckPolicy?: ModeRecheckPolicy | "legacy";
      /** 明确结论（网络/超时/错配等不能由 settleField 从回执推导的路径）。 */
      override?: SessionOptionFieldSettlement;
      message: string | null;
      releaseWarning?: string;
      preserveDraft: boolean;
    };
    const records = new Map<string, FieldRecord>();
    for (const change of changes) {
      records.set(change.key, {
        key: change.key,
        submitted: change.value,
        relative: false,
        relativeFrom: null,
        attempted: false,
        write: "none",
        verified: false,
        readConfirmed: false,
        message: null,
        preserveDraft: false,
      });
    }
    /** 可能已写且尚未独立确认的字段：只有这些进入待核对（未发出/明确拒绝/已确认
     *  都不算未决——避免整批锁与逐字段结算脱节）。 */
    const unresolvedTargets = (): Record<string, string> => {
      const targets: Record<string, string> = {};
      for (const change of changes) {
        const record = records.get(change.key);
        if (record === undefined) continue;
        if (!record.attempted) continue;
        if (record.write === "failed" || record.readConfirmed) continue;
        if (record.precommitLock) continue;
        if (!record.relative) targets[change.key] = change.value;
      }
      return targets;
    };
    const unresolvedRelative = (): Record<string, string | null> => {
      const relative: Record<string, string | null> = {};
      for (const record of records.values()) {
        if (
          (record.relative || record.precommitLock) &&
          record.attempted &&
          record.write !== "failed" &&
          !record.readConfirmed
        ) {
          // 未提交阶段：只要求读到任何权威非 null 值（null 基线 = 无「必须变化」
          // 约束），因为根本没走到提交，不该等目标档也不该等变化。
          relative[record.key] = record.precommitLock ? null : record.relativeFrom;
        }
      }
      return relative;
    };
    /** 早期登记（POST 后、终态结算前卸载也能留下原目标）；最终集合由
     *  [`settlePendingLock`] 在整批收口时整体替换。
     *
     *  **默认策略 = unknown**（P1 复审）：本函数只在**写入尝试之后**调用
     *  （key_sent 未确认、步间/末读失败、超时、POST 异常）。这些路径的共同点是
     *  「提交状态未知」——绝不能落 legacy（legacy 在 null 基线下接受任意非空
     *  读数，读到旧档就会解锁并允许再发一次相对动作）。 */
    const lockRecheck = (policy: ModeRecheckPolicy | "legacy" = "unknown"): void => {
      const targets = unresolvedTargets();
      const relative = unresolvedRelative();
      const fields = [...Object.keys(targets), ...Object.keys(relative)];
      if (fields.length === 0) return;
      setSessionOptionNeedsRecheck(
        requestSession,
        TERMINAL_MODE_OPERATION_CHANNEL,
        pairingEpochAtStart,
        true,
        undefined,
        fields,
        targets,
        applyTargetKey,
        relative,
        policy
      );
    };
    /** 整批收口：把该冻结目标的未决集合替换为「已尝试且未独立确认」的最终字段；
     *  空集合 = 没有任何可能已写未确认项，撤锁（含已确认/明确拒绝/未发送字段）。
     *  **核对策略随未决字段保留**：失败回执已按阶段登记 uncommitted/committed/
     *  unknown 时，不能被结算默认值冲回 legacy（否则未提交锁会重新要求目标档、
     *  未知锁会退化成「读到旧档即解锁」）。同批字段策略不一致时取 **unknown**
     *  （「可能已写但阶段不明」——绝不放宽成 legacy 的旧档即解锁）。 */
    const settlePendingLock = (): void => {
      const targets = unresolvedTargets();
      const relative = unresolvedRelative();
      const unresolvedKeys = new Set([...Object.keys(targets), ...Object.keys(relative)]);
      const policies = new Set(
        [...unresolvedKeys].map(
          // 从未按阶段分类的字段 = 写入尝试后状态未知（不是 legacy 的「读旧档
          // 即解锁」口径）——默认按 unknown 结算。
          (key) => records.get(key)?.recheckPolicy ?? ("unknown" as const)
        )
      );
      const policy: ModeRecheckPolicy | "legacy" =
        policies.size === 1 ? ([...policies][0] as ModeRecheckPolicy | "legacy") : "unknown";
      replaceSessionOptionPending(
        requestSession,
        TERMINAL_MODE_OPERATION_CHANNEL,
        pairingEpochAtStart,
        [...unresolvedKeys],
        targets,
        applyTargetKey,
        relative,
        policy
      );
    };
    /** 最终回读不可用/来自旧代际：未证实字段一律 unknown（已独立核实的保住证据）。 */
    const settleUnconfirmed = (): void => {
      lockRecheck();
      for (const change of changes) {
        const record = records.get(change.key);
        if (record === undefined) continue;
        if (record.write !== "key_sent" || record.override !== undefined || record.readConfirmed)
          continue;
        record.override = "unknown";
        record.message = i18n.t("mobile.sessionOptions.writeUnknown");
        record.preserveDraft = true;
      }
    };
    /** 把一次有效最终回读逐字段结算：非空不匹配 → unknown；缺失 → accepted。 */
    const applyFinalObservation = (observed: Map<string, string | null>): void => {
      for (const change of changes) {
        const record = records.get(change.key);
        if (record === undefined) continue;
        if (record.write !== "key_sent" || record.override !== undefined) continue;
        const hasField = observed.has(change.key);
        // 步间回读已证实的字段：最终读没覆盖它时保留既有证据（不因缺组降格）。
        if (record.readConfirmed && !hasField) continue;
        const value = hasField ? (observed.get(change.key) ?? null) : null;
        // 相对动作没有可预测目标：未知起手读到实际档即可；已知起手仍读到原档
        // 说明没有观察到切换，不得虚报 confirmed。直达动作继续逐字比较提交目标。
        const relativeChanged =
          value !== null && record.relativeFrom !== null && value !== record.relativeFrom;
        const expected = record.relative && relativeChanged ? value : record.submitted;
        const state =
          record.relative && value !== null && !relativeChanged
            ? "unknown"
            : settleField(target, settlementTarget(), expected, {
                status: record.write,
                verified: record.verified,
                observed: value,
              });
        if (state === "confirmed") {
          record.readConfirmed = true;
          record.observed = value;
          record.message = i18n.t("mobile.sessionOptions.writeConfirmed");
          record.preserveDraft = false;
        } else if (state === "unknown") {
          record.override = "unknown";
          record.message = i18n.t("mobile.sessionOptions.writeUnknown");
          record.preserveDraft = true;
          lockRecheck();
        } else {
          // accepted：回读成功但该字段没有权威值（缺失/记忆/未知）。必须把
          // 「本次没有可用观测」写回 record，否则 buildOutcomes 会拿 verified
          // 回执重新结算成 confirmed（记忆值恰好命中即假确认的根因）。
          record.observed = value;
          record.message = i18n.t(
            record.verified ? "mobile.mode.sentVerifyHint" : "mobile.sessionOptions.writeAccepted"
          );
          lockRecheck();
        }
      }
    };
    const buildOutcomes = (): SessionOptionWriteOutcome[] =>
      changes.map((change) => {
        const record = records.get(change.key);
        if (record === undefined) {
          return { key: change.key, state: "failed" as const, message: null, preserveDraft: true };
        }
        let state: SessionOptionFieldSettlement;
        if (record.override !== undefined) state = record.override;
        else if (record.write === "failed" || record.write === "none") state = "failed";
        else if (record.readConfirmed) state = "confirmed";
        else
          state = settleField(target, settlementTarget(), record.submitted, {
            status: record.write,
            verified: record.verified,
            observed: record.observed,
          });
        let message = record.message;
        if (state === "confirmed" && message === null)
          message = i18n.t("mobile.sessionOptions.writeConfirmed");
        if (state === "failed" && message === null)
          message =
            record.write === "none"
              ? i18n.t("mobile.sessionOptions.writeNotSubmitted")
              : i18n.t("mobile.sessionOptions.writeUnknown");
        if (state === "unknown" && message === null)
          message = i18n.t("mobile.sessionOptions.writeUnknown");
        if (state === "accepted" && message === null)
          message = i18n.t(
            record.verified ? "mobile.mode.sentVerifyHint" : "mobile.sessionOptions.writeAccepted"
          );
        if (record.releaseWarning && !message?.includes(record.releaseWarning)) {
          message = [message, record.releaseWarning].filter(Boolean).join("；");
        }
        return {
          key: change.key,
          state,
          message,
          // 明确拒绝（零写）与未提交才回退到基线；unknown/accepted 保留待核对草稿。
          preserveDraft:
            record.preserveDraft ||
            state === "unknown" ||
            state === "accepted" ||
            (state === "failed" && record.write === "none"),
        };
      });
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
        baseline = await bounded(fetchSessionMode(requestSession, identityAtStart));
      } catch (error) {
        if (!targetStillCurrent()) return [];
        lastSharedReadRevisionRef.current = operation.revision;
        // 写前基线的任何失败（含超时）都发生在**任何 POST 之前 = 明确零写**：
        // 不登记待核对、不显示「结果未知」，让用户直接重试。
        const failed = changes.map((change) => ({
          key: change.key,
          state: "failed" as const,
          message:
            error instanceof SessionOptionApplyTimeoutError
              ? i18n.t("mobile.sessionOptions.writeNotSubmitted")
              : terminalModeErrorText(error),
          preserveDraft: true,
        }));
        if (aliveRef.current && sessionRef.current === requestSession) {
          reportNotice(terminalOutcomeNotice(failed));
        }
        return failed;
      }
      if (!targetStillCurrent()) return [];
      const baselineOptions = projectTerminalModeOptions(baseline);
      const hasConflict = changes.some((change) => {
        const original = view?.groups?.find((group) => group.id === change.key);
        const current = baseline.groups?.find((group) => group.id === change.key);
        if (!original || !current) return true;
        if (original.current !== null && original.current === current.current) return false;
        // 仅在首读与写前权威读都为未知、且动作本身有 C1 未知态资格时放行。
        // 已知→未知、未知→已知或普通字段仍按冲突零写，避免用过期画面盲动。
        return !(
          current.current === null &&
          baselineOptions.find((option) => option.key === change.key)?.allowUnknownCurrent === true
        );
      });
      if (hasConflict) {
        lastSharedReadRevisionRef.current = operation.revision;
        return changes.map((change) => ({
          key: change.key,
          state: "failed" as const,
          message: i18n.t("mobile.sessionOptions.writeNotSubmitted"),
          preserveDraft: true,
        }));
      }
      for (const [index, change] of changes.entries()) {
        // 中间状态失效（换配对/切会话/切工具实例/owner 被顶掉）：立即停止后续
        // POST。已获得的字段证据留在 records 里如实结算；切目标后的旧组件结果由
        // 调用方按会话丢弃。
        if (!targetStillCurrent()) return [];
        if (!aliveRef.current) return [];
        // **整批单 owner**：owner 已不是当前写主 → 后续步骤零写；此前已发出的
        // 字段仍由收口时的未决集合保留（不把未发送字段算作未决）。
        if (!isSessionOptionOperationOwner(operation)) {
          break;
        }
        const record = records.get(change.key);
        if (record === undefined) continue;
        const group = (baseline?.groups ?? []).find(
          (candidate: ModeGroupView) => candidate.id === change.key
        );
        if (group === undefined) {
          record.write = "none";
          record.message = i18n.t("mobile.mode.noMechanism");
          break;
        }
        record.relative = group.step;
        record.relativeFrom = group.current;
        // **P1 复审（与 ModeBar 同一契约）**：step 是相对动作，落点由「操作前
        // 是哪一档」决定。写前锁内权威重读若仍拿不到非 null 基线，POST 一旦
        // 响应丢失，核对锁既无目标档也无基线——之后读到任何档都无法证明本次
        // 动作的落点，只能永久锁死或退回「任意档放行」。因此这里**零 POST**：
        // 不登记核对锁、保留重读入口，明确提示用户到终端确认当前档后再操作。
        // **未知档相对动作**（P1，与后端同一政策）：step 组在选项集不含扩权档时
        // 允许**一次**相对动作——不推定目标档（relativeFrom=null），回读走有界
        // 轮询且不谎报成功（recheck 策略 unknown）。只有「无权威观测来源」仍拒绝。
        // 选项集与 `allowsUnknownTerminalAction` 的调用面保持**同一推导**：
        // 可选项 = tiers 中 selectable 项（投影层同款），不从 UI choices 反推；
        // 控件面取投影结果的 control（step/toggle/select），避免组标志与投影漂移。
        const projected = baselineOptions.find((option) => option.key === change.key);
        const projectedChoices = group.tiers
          .filter((tier) => tier.selectable)
          .map((tier) => ({ value: tier.mode, label: tier.label }));
        const relativeAllowed =
          record.relative === true &&
          projected !== undefined &&
          allowsUnknownTerminalAction(
            baseline,
            group,
            projected.control ?? (group.step ? "step" : "toggle"),
            projectedChoices
          );
        // **真实未知档 = currentSource 'null'**（P1）：GET 读不到档时来源恒为
        // 'null'（后端现在如此下发），旧顺序先按来源拒绝会让「已证安全相对动作」
        // 分支永不可达。顺序改为：已登记资格（allowUnknownCurrent，来自投影的
        // 同一判据）→ 放行；否则才按来源/当前值拒绝。
        // memory/已知来源不受影响：relativeAllowed 只在 current===null 时为真。
        if (record.relative && !relativeAllowed) {
          const authoritative = isAuthoritativeModeObservation(group.currentSource);
          if (!authoritative || group.current === null) {
            record.write = "none";
            record.message = i18n.t("mobile.mode.unknownCurrentNoBaseline");
            record.preserveDraft = true;
            break;
          }
        }
        try {
          if (Date.now() >= applyDeadlineAt) throw new SessionOptionApplyTimeoutError();
          // POST 前最后一次复核：owner + 冻结目标（身份在请求里一并下发）。
          // 任一失效 → 本步（及后续）明确零写：不登记未决、不显示「结果未知」。
          if (!ownerStillCurrent()) {
            record.write = "none";
            record.message = i18n.t("mobile.sessionOptions.writeNotSubmitted");
            record.preserveDraft = true;
            break;
          }
          // 从这一刻起本次写请求可能已送达：网络失败/超时也算「可能已写」，
          // 显式核对必须按目标值比对（未发出的后续字段不在此列）。
          record.attempted = true;
          const result = await bounded(
            sessionModeSwitch(
              requestSession,
              change.value as MamMode,
              group.id,
              identityAtStart,
              change.stepFrom
                ? { from: change.stepFrom, confirmed: change.stepConfirmed === true }
                : undefined
            )
          );
          if (!targetStillCurrent()) return [];
          if (!aliveRef.current) return [];
          if (result.status === "key_sent") {
            record.write = "key_sent";
            record.verified = result.verified;
            record.releaseWarning = result.releaseWarning
              ? i18n.t("mobile.mode.releaseWarning")
              : undefined;
            record.message = result.hint ?? null;
            // **任何已投递的 POST 都先登记未决**（verified 也一样）：末读确认前
            // 组件卸载/重挂不得让第二入口绕过核对直接再写。
            lockRecheck();
          } else {
            const recheckPolicy = modeRecheckPolicy(result);
            if (recheckPolicy !== null) {
              // 已有写入发生（结构化阶段/释放警告/旧不确定文案）：先登记核对锁，
              // 展示已写阶段与防重提示，不允许第二入口绕过核对再写。
              record.write = "none";
              // 未提交阶段只要求读到权威值（原档亦可）；committed 要求目标档；
              // unknown 无基线时不能仅凭旧档解锁（命中目标档可解锁）。
              record.precommitLock = recheckPolicy === "uncommitted";
              record.recheckPolicy = recheckPolicy;
              lockRecheck(recheckPolicy);
              record.override = "unknown";
              const stage = result.writtenStage
                ? i18n.t(`mobile.mode.writtenStage.${result.writtenStage}`)
                : "";
              // 独立复位警告必须可见（与 ModeBar 同款）：错误码本地化会替换整句，
              // 阶段/复位事实不能只靠 error 文案。
              const releaseWarning = result.releaseWarning
                ? i18n.t("mobile.mode.releaseWarning")
                : "";
              record.message = [stage, i18n.t("mobile.sessionOptions.writeUnknown"), releaseWarning]
                .filter(Boolean)
                .join("；");
              record.preserveDraft = true;
            } else {
              record.write = "failed";
              record.message = explicitZeroWriteCode(result.error)
                ? i18n.t("mobile.sessionOptions.writeNotSubmitted")
                : formatInvokeError(result.error, i18n.t);
            }
            break;
          }
          if (index < changes.length - 1) {
            let next: SessionModeView;
            try {
              next = await bounded(fetchSessionMode(requestSession, identityAtStart));
            } catch {
              if (!targetStillCurrent()) return [];
              // 步间回读失败 = 该字段未被证实；不能继续拿旧基线写后续字段。
              // 锁同样先于挂载判定登记（卸载后重挂仍须核对）。
              lockRecheck();
              if (!aliveRef.current) return [];
              record.override = "unknown";
              record.message = i18n.t("mobile.sessionOptions.writeUnknown");
              record.preserveDraft = true;
              break;
            }
            if (!targetStillCurrent()) return [];
            const observed = next.groups?.find((candidate) => candidate.id === change.key);
            const authoritative = isAuthoritativeModeObservation(observed?.currentSource);
            const actual = authoritative ? (observed?.current ?? null) : null;
            // `memory`/`null` 不是本次写的证据。相对动作读取实际非空档；直达动作
            // 必须等于提交目标，二者都不拿旧 wire 占位值冒充预期落点。
            const matches = record.relative
              ? actual !== null && record.relativeFrom !== null && actual !== record.relativeFrom
              : actual === change.value;
            if (!matches) {
              lockRecheck();
              if (!aliveRef.current) return [];
              record.observed = actual;
              record.override = "unknown";
              record.message = i18n.t("mobile.sessionOptions.writeUnknown");
              record.preserveDraft = true;
              break;
            }
            if (!aliveRef.current) return [];
            record.readConfirmed = true;
            record.observed = actual;
            record.message = i18n.t("mobile.sessionOptions.writeConfirmed");
            const remainingConflict = changes.slice(index + 1).some((remaining) => {
              const before = baseline.groups?.find((candidate) => candidate.id === remaining.key);
              const after = next.groups?.find((candidate) => candidate.id === remaining.key);
              return (
                !before || !after || before.current === null || before.current !== after.current
              );
            });
            baseline = next;
            if (remainingConflict) {
              // 后续字段的写前基线已漂移：不写，未提交项保持待核对。
              lockRecheck();
              break;
            }
          }
        } catch (error) {
          // 本步 POST 未发出（预算/写前复核失败）= 明确零写；已发出后失败才可能是
          // 未知（网络/超时）。
          const zeroWrite = !record.attempted;
          const state = zeroWrite ? "failed" : classifyTerminalModeWriteError(error);
          record.override = state;
          // 明确零投递（业务拒绝 / 屏读不可用 / 会话结束等）不进入「可能已写」
          // 未决集合；只有未知结果才上核对锁。
          if (state === "failed") record.write = "failed";
          record.message = zeroWrite
            ? i18n.t("mobile.sessionOptions.writeNotSubmitted")
            : error instanceof SessionOptionApplyTimeoutError || state === "unknown"
              ? // 网络层/5xx/无法识别的失败 = 可能已送达：界面口径必须是「结果未知」，
                // 不得把裸网络串（「网络异常——详见日志」）当结论展示。
                i18n.t("mobile.sessionOptions.writeUnknown")
              : terminalModeErrorText(error);
          record.preserveDraft = true;
          if (state === "unknown") lockRecheck();
          break;
        }
      }
      // C08：总预算已耗尽（后续步骤/回读都会被立即拒绝）→ 未被关联回读证实的字段
      // 一律「结果未知」，已由回读证实的字段保留证据。绝不静默解锁、绝不把未回读
      // 的步当成已生效。
      if (Date.now() >= applyDeadlineAt) {
        lockRecheck();
        for (const record of records.values()) {
          if (
            record.write === "key_sent" &&
            !record.readConfirmed &&
            record.override === undefined
          ) {
            record.override = "unknown";
            record.message = i18n.t("mobile.sessionOptions.writeUnknown");
            record.preserveDraft = true;
          }
        }
      }
      // F09 修复轮 2：**先落会话级 notice，再做回读**——回读若降级（step/toggle/
      // 只读/无选项）会让工具带当场返回 null，Slot 内的 outcome 来不及上报；
      // 提示必须先送出，否则「已提交/失败」在收起/降级后丢失。
      if (aliveRef.current && sessionRef.current === requestSession && targetStillCurrent()) {
        reportNotice(terminalOutcomeNotice(buildOutcomes()));
      }
      // **写后权威回读 = 本次 Apply 唯一的确认依据**（C08 / I5）。
      //
      // 旧实现只在超时路径收口：非 timeout 的网络异常被吞，字段维持 confirmed；
      // 非空但仍是旧值的回读也只在「未验证」分支被识别。现在任何终态回读失败
      // （超时/断网/5xx）与任何不可归因的响应（旧配对代际、被新写顶掉的 ticket）
      // 都按「未证实」结算，绝不 confirmed。
      if ([...records.values()].some((record) => record.write === "key_sent")) {
        try {
          const ticket = beginSessionOptionRead(
            requestSession,
            TERMINAL_MODE_OPERATION_CHANNEL,
            operation
          );
          const next = await bounded(fetchSessionMode(requestSession, identityAtStart));
          if (!aliveRef.current) return [];
          if (!targetStillCurrent()) {
            // 响应来自旧配对代际/旧目标：**丢弃整条回执**（F05：换主机的残影不得
            // 进入新配对的界面/锁/草稿）。绝不作成本次 Apply 的有效回执。
            lastSharedReadRevisionRef.current = operation.revision;
            return [];
          }
          if (!shouldAcceptSessionOptionRead(ticket)) {
            // 本次回读票已被更新的写顶掉：不能结算本次 Apply 的任何未证实字段。
            settleUnconfirmed();
            const superseded = buildOutcomes();
            if (aliveRef.current && sessionRef.current === requestSession)
              reportNotice(terminalOutcomeNotice(superseded));
            lastSharedReadRevisionRef.current = operation.revision;
            return superseded;
          }
          // groups 缺失时没有字段级证据，最多 accepted。step/toggle 只是写入形态，
          // 不再抹掉组内 currentSource=screen 的实际回读：相对动作尤其需要这份动态结果。
          const degraded = !next.groups;
          if (degraded) {
            for (const record of records.values()) {
              if (
                record.write === "key_sent" &&
                !record.readConfirmed &&
                record.override === undefined
              ) {
                record.observed = null;
                record.message = i18n.t("mobile.sessionOptions.writeAccepted");
                lockRecheck();
              }
            }
          } else {
            const observed = new Map<string, string | null>();
            for (const group of next.groups ?? []) {
              // `memory`/`null` 只是上次状态/未知：本次写不得据此确认或清锁。
              observed.set(
                group.id,
                isAuthoritativeModeObservation(group.currentSource) ? group.current : null
              );
            }
            applyFinalObservation(observed);
          }
          if (aliveRef.current && sessionRef.current === requestSession && targetStillCurrent()) {
            setView(next);
          }
        } catch {
          if (!aliveRef.current) return [];
          // 终态回读任何失败（超时/断网/HTTP 错误）都不是「已确认」。
          settleUnconfirmed();
        }
      }
      if (!targetStillCurrent()) {
        // 旧配对代际/旧目标：不向当前界面回填任何回执（新配对会重新现读）。
        lastSharedReadRevisionRef.current = operation.revision;
        return [];
      }
      const finalOutcomes = buildOutcomes();
      if (aliveRef.current && sessionRef.current === requestSession)
        reportNotice(terminalOutcomeNotice(finalOutcomes));
      lastSharedReadRevisionRef.current = operation.revision;
      return finalOutcomes;
    } finally {
      // 未决集合只收「已尝试且未独立确认」的最终字段；卸载/提前返回也一致。
      settlePendingLock();
      finishSessionOptionOperation(operation);
      if (busyOwnerRef.current?.id === operation.id) {
        busyOwnerRef.current = null;
        if (aliveRef.current) setBusyEpoch(null);
        if (aliveRef.current && sessionRef.current === requestSession) setBusy(false);
      }
    }
  };

  // 旧目标（换工具/resume 成新实例）的未决记录单独保留；本实例无法核对，如实
  // 提示用户回到原终端确认（不冒充可核对、不自动清）。
  // 渲染期只读 props（refs 只在 effect/事件里读写；同值镜像布局 effect 更新）。
  const currentTargetKey = sessionOptionTargetKey({
    agentType: session.agentType ?? "",
    pid: session.pid,
  });
  const hasStalePending = sessionOptionPendingTargetKeys(
    session.id,
    TERMINAL_MODE_OPERATION_CHANNEL
  ).some((key) => key !== "" && key !== currentTargetKey);

  return (
    <>
      {hasStalePending && (
        <p
          data-testid="session-options-stale-pending"
          role="status"
          className="px-1 pb-1 text-[11px] text-amber-700 dark:text-amber-400"
        >
          {i18n.t("mobile.sessionOptions.stalePending")}
        </p>
      )}
      <SessionOptionsSlot
        sessionId={session.id}
        toolLabel={toolLabel}
        sessionLabel={sessionLabel}
        options={options}
        busy={(busy && busyEpoch === currentPairingEpoch()) || sharedBusy}
        refreshing={refreshing}
        requiresRecheck={sessionOptionNeedsRecheck(
          session.id,
          TERMINAL_MODE_OPERATION_CHANNEL,
          currentTargetKey
        )}
        onApply={handleApply}
        onRecheck={recheckOptions}
        onOpen={handleOpen}
        onNoticeChange={reportNotice}
        modeDegraded={degradedKind === null ? undefined : { kind: degradedKind }}
        className="composer-session-options"
      />
    </>
  );
}

/**
 * 终端模式写入异常的确定度（T08 fix 1）：
 * - 网络层（status=null）/ 5xx / 无法识别的 4xx：按键**可能已经送达** → `unknown`；
 * - 后端明确拒绝（no_session / no_mechanism / blocked_by_dialog / blocked_by_question /
 *   app_form_pending）：`failed`。
 * 只有明确拒绝才显示「修改失败」，未知态必须显示「结果未知」并提供重新核对。
 */
/** 后端/T01 身份校验的**明确零写**错误码（请求在任何注入之前被拒绝）。 */
export { classifyTerminalModeWriteError, explicitZeroWriteCode } from "./api";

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
    if (error.status === 409 && error.data?.error === "macos_interaction_read_only") {
      return macosReadOnlyCopy(error);
    }
    if (explicitZeroWriteCode(error.data?.error as string | undefined)) {
      // 身份/目标在注入前被拒：明确零写，不显示「结果未知」。
      return i18n.t("mobile.sessionOptions.writeNotSubmitted");
    }
    return formatInvokeError(error.message, i18n.t);
  }
  return String(error);
}
