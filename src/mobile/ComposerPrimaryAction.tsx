// T11：共享的发送／终止主位（2026-11-25）
//
// 职责：只负责「主位唯一动作」的视觉、结构、可访问名称与回调转发。真实能力、
// 会话状态与发送/终止门仍由各来源适配器提供——本组件不探测、不猜、不发请求。
//
// 真值表（D24，spec §8.2；纯函数锁定，来源必须按同一表决定 kind）：
// - 非运行 + 空草稿 → 发送（禁用：没有草稿）；
// - 非运行 + 有草稿 → 发送（canSend 为 false 才禁用；undefined 沿用既有草稿可发送语义）；
// - 运行 + 空草稿   → 终止（canStop 为 true 才可用，否则禁用并带原因）；
// - 运行 + 有草稿   → 发送（入队）；此状态绝不把终止当主位。
//
// 「运行 + 空 + 不能终止」仍报告 kind=stop：主位语义不因不可执行而漂移成发送；
// 来源在对应位置说明原因（spec §8.2「操作状态」）。来源若尚未完成终止能力核验，
// 可保留自身旧的降级入口（T12/T13 负责迁移），但不得用本组件伪造可执行的终止。
import { SendHorizontal, Square } from "lucide-react";
import i18n from "@/i18n";

/** 主位唯一动作类型（发送 / 终止共用同一个固定主位）。 */
export type PrimaryActionKind = "send" | "stop";

/** 主位禁用原因码（稳定机器码；文案由 [primaryDisabledReasonText] 单点映射）。 */
export type PrimaryDisabledReason = "no_draft" | "send_unavailable" | "stop_unavailable";

export interface PrimaryActionInput {
  /** 会话回合运行中（必须来自来源的新鲜运行态，不看本地忙态/看板颜色）。 */
  running: boolean;
  /** 是否有草稿：正文非空 **或** 有附件（附件也算草稿，不能误触终止）。 */
  hasDraft: boolean;
  /** 发送门（来源既有规则）。undefined = 沿用「有草稿即可发送」的旧语义。 */
  canSend?: boolean;
  /** 终止门（来源既有守卫；undefined/false = 不可执行终止）。 */
  canStop?: boolean;
}

export interface PrimaryActionResult {
  kind: PrimaryActionKind;
  enabled: boolean;
  /** 仅在禁用时给出；启用态不带原因。 */
  reason?: PrimaryDisabledReason;
}

/** 纯函数：无副作用、无 DOM/网络依赖，决策表可逐分支单测锁定。 */
export function derivePrimaryAction(input: PrimaryActionInput): PrimaryActionResult {
  if (input.running) {
    if (input.hasDraft) {
      return input.canSend === false
        ? { kind: "send", enabled: false, reason: "send_unavailable" }
        : { kind: "send", enabled: true };
    }
    return input.canStop === true
      ? { kind: "stop", enabled: true }
      : { kind: "stop", enabled: false, reason: "stop_unavailable" };
  }
  if (!input.hasDraft) return { kind: "send", enabled: false, reason: "no_draft" };
  return input.canSend === false
    ? { kind: "send", enabled: false, reason: "send_unavailable" }
    : { kind: "send", enabled: true };
}

/** 禁用原因码 → i18n 键尾段（机器码与键名分开，避免下划线/驼峰漂移）。 */
const REASON_KEY: Record<PrimaryDisabledReason, string> = {
  no_draft: "noDraft",
  send_unavailable: "sendUnavailable",
  stop_unavailable: "stopUnavailable",
};

/** 禁用原因 → 文案（渲染期现取，语言切换后新 UI 跟随生效语言）。 */
export function primaryDisabledReasonText(reason?: PrimaryDisabledReason): string | null {
  if (reason === undefined) return null;
  return i18n.t(`mobile.composer.primaryReason.${REASON_KEY[reason]}`);
}

export interface ComposerPrimaryActionProps {
  /** [derivePrimaryAction] 的结果（或来源等价决策）。 */
  action: PrimaryActionResult;
  /** 当前主位为发送时的回调。 */
  onSend: () => void;
  /** 当前主位为终止时的回调。 */
  onStop: () => void;
  /** 发送在途（仅切换文案/禁用，不改变主位类型）。 */
  sendBusy?: boolean;
  paused?: boolean;
  /** 终止在途（仅切换文案/禁用，不改变主位类型）。 */
  stopBusy?: boolean;
  /** 数据锚点：保留各来源既有 testid（composer-send/composer-stop/zcode-send）。 */
  testId?: string;
  sendLabel?: string;
  sendingLabel?: string;
  stopLabel?: string;
  stoppingLabel?: string;
  /** 仅用于来源在按钮上补充可读原因（title）；可见原因行仍由来源就地渲染。 */
  reasonText?: string | null;
  className?: string;
}

/**
 * 唯一主位按钮：图标、标签、可访问名称与实际回调都由 `action.kind` 同步决定。
 * 每状态只渲染这一个按钮；紧凑终止入口只能由来源在其**不是**主位时另行提供。
 */
export default function ComposerPrimaryAction({
  action,
  onSend,
  onStop,
  sendBusy = false,
  paused = false,
  stopBusy = false,
  testId = "composer-primary",
  sendLabel,
  sendingLabel,
  stopLabel,
  stoppingLabel,
  reasonText,
  className,
}: ComposerPrimaryActionProps) {
  const isStop = action.kind === "stop";
  const busy = isStop ? stopBusy : sendBusy;
  const label = isStop
    ? busy
      ? (stoppingLabel ?? i18n.t("mobile.composer.stopStopping"))
      : (stopLabel ?? i18n.t("mobile.composer.stop"))
    : busy
      ? (sendingLabel ?? i18n.t("mobile.composer.sending"))
      : (sendLabel ?? i18n.t("mobile.composer.send"));
  const Icon = isStop ? Square : SendHorizontal;
  const classes = [
    "ui-button",
    "composer-primary",
    isStop ? "ui-button--danger" : "ui-button--primary",
    className,
  ]
    .filter(Boolean)
    .join(" ");

  return (
    <button
      type="button"
      data-testid={testId}
      data-paused={!isStop && paused ? "true" : undefined}
      data-primary-action={action.enabled ? action.kind : "disabled"}
      data-primary-mode={action.kind}
      data-primary-icon={action.kind}
      data-primary-reason={action.reason}
      disabled={!action.enabled}
      aria-label={label}
      title={reasonText ?? undefined}
      onClick={isStop ? onStop : onSend}
      className={classes}
    >
      <Icon size={14} aria-hidden="true" />
      <span>{label}</span>
    </button>
  );
}
