/**
 * T14：问答卡共享的题目导航、进度与状态位（spec §8.2 / §8.5）。
 *
 * 只承载**展示与转发**：
 * - `QuestionNavigation`：宿主只允许逐题时（`mode="host"`）只出 prev/next，
 *   是否真正能前进由调用方按能力位决定；长题组（`mode="steps"`）给题号跳转。
 *   `readOnly`（已答历史）只渲染静态题号，不生成任何按钮。
 * - `QuestionProgress`：题号 / 总数 + progressbar 语义，供卡头统一摆放。
 * - `QuestionStatus`：等待回执 / 失败 / 历史说明共用同一底部反馈位。
 *
 * 各来源的答题链路（注入、回执、屏读纠偏、协议提交）仍留在各自卡片内，
 * 本文件不发起任何请求，也不猜测来源能力。
 */
import type { ReactNode } from "react";
import i18n from "@/i18n";

export type QuestionNavMode = "host" | "steps";

export interface QuestionNavigationProps {
  /** 当前题下标（0 起） */
  current: number;
  total: number;
  /** host = 宿主逐题前进/后退；steps = 宿主允许直接跳题 */
  mode?: QuestionNavMode;
  onPrev?: () => void;
  onNext?: () => void;
  /** steps 模式跳题（宿主确实支持任意切题时才传） */
  onSelect?: (index: number) => void;
  /** steps 每格是否可选（如协议逐题：当前题未答时禁止向前跳，只许回看） */
  canSelect?: (index: number) => boolean;
  /** 等待回执 / 已提交：所有导航动作一起禁用 */
  disabled?: boolean;
  /** 只禁用上一题（例如宿主停在首题） */
  prevDisabled?: boolean;
  /** 只禁用下一题（例如当前题未作答，宿主不允许前进） */
  nextDisabled?: boolean;
  /**
   * 已答历史：只作静态指示，不提供任何按钮。
   * Named exception（T14 复审）：当前生产调用方尚未接入（协议历史使用独立只读列表，
   * 终端历史由 `available=false` 自隐）；保留给后续历史查看入口。
   */
  readOnly?: boolean;
  /** 覆盖「是否显示上一题」；默认 current > 0 */
  showPrev?: boolean;
  /** 单题（或 0 题兜底）也渲染导航——仅当来源确实需要「确认答案」这一步时传。
   *  单题不显示题号进度、也不显示上一题（短单题内联，不出现无意义页码）。 */
  showForSingle?: boolean;
  prevLabel?: string;
  nextLabel?: string;
  nextSuffix?: string;
  /** 保留各来源既有 testid（迁移期不破旧用例） */
  prevTestId?: string;
  nextTestId?: string;
  stepTestIdPrefix?: string;
  testId?: string;
  className?: string;
}

const NAV_BUTTON =
  "min-h-11 rounded-full px-3 py-1.5 text-xs font-medium focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--btnp)] disabled:opacity-40";

/** 题目导航（统一底部）。总题数 <= 1 时不出导航。 */
export default function QuestionNavigation({
  current,
  total,
  mode = "host",
  onPrev,
  onNext,
  onSelect,
  canSelect,
  disabled = false,
  prevDisabled = false,
  nextDisabled = false,
  readOnly = false,
  showPrev,
  showForSingle = false,
  prevLabel,
  nextLabel,
  nextSuffix,
  prevTestId = "question-nav-prev",
  nextTestId = "question-nav-next",
  stepTestIdPrefix = "question-nav-step",
  testId = "question-navigation",
  className = "",
}: QuestionNavigationProps) {
  if (total <= 1 && !showForSingle) return null;
  const showPrevButton = showPrev ?? current > 0;

  // 已答历史：题号只作静态指示（可读、可定位），没有任何可发动作。
  if (readOnly) {
    return (
      <div
        data-testid={testId}
        data-mode={mode}
        data-readonly="true"
        className={`mt-2 flex flex-wrap items-center gap-1.5 text-xs text-[var(--mut)] ${className}`}
      >
        <span data-testid="question-nav-readonly" className="font-medium text-[var(--tx)]">
          {i18n.t("mobile.question.navReadonly", { current: current + 1, total })}
        </span>
        <span aria-hidden="true" className="flex flex-wrap gap-1">
          {Array.from({ length: total }).map((_, i) => (
            <span
              key={`question-nav-ro-${i}`}
              className={`inline-flex h-5 min-w-5 items-center justify-center rounded-full px-1 text-[10px] ${
                i === current
                  ? "bg-[var(--btnp)]/20 font-semibold text-[var(--tx)]"
                  : "bg-[var(--btnp)]/5 text-[var(--mut)]"
              }`}
            >
              {i + 1}
            </span>
          ))}
        </span>
      </div>
    );
  }

  return (
    <div
      data-testid={testId}
      data-mode={mode}
      data-disabled={disabled ? "true" : undefined}
      className={`mt-2 flex flex-wrap items-center gap-1.5 ${className}`}
      role="group"
      aria-label={i18n.t("mobile.question.navAria")}
    >
      {mode === "steps" && (
        <div className="flex flex-wrap items-center gap-1" data-testid="question-nav-steps">
          {Array.from({ length: total }).map((_, i) => (
            <button
              key={`question-nav-step-${i}`}
              type="button"
              data-testid={`${stepTestIdPrefix}-${i}`}
              data-current={i === current ? "true" : undefined}
              aria-label={i18n.t("mobile.question.navStepAria", { index: i + 1 })}
              aria-current={i === current ? "step" : undefined}
              disabled={disabled || onSelect === undefined || (canSelect ? !canSelect(i) : false)}
              onClick={() => onSelect?.(i)}
              className={`inline-flex min-h-11 min-w-11 items-center justify-center rounded-full px-1.5 text-xs font-medium focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--btnp)] disabled:opacity-40 ${
                i === current
                  ? "bg-[var(--btnp)] text-[var(--btnpt)]"
                  : "bg-[var(--btnp)]/10 text-[var(--tx)] hover:bg-[var(--btnp)]/20"
              }`}
            >
              {i + 1}
            </button>
          ))}
        </div>
      )}
      <div className="ml-auto flex flex-wrap items-center gap-1.5">
        {showPrevButton && (
          <button
            type="button"
            data-testid={prevTestId}
            disabled={disabled || prevDisabled || onPrev === undefined}
            onClick={onPrev}
            className={`${NAV_BUTTON} bg-[var(--btnp)]/10 text-[var(--tx)] hover:bg-[var(--btnp)]/20`}
          >
            {prevLabel ?? i18n.t("mobile.question.prev")}
          </button>
        )}
        {onNext !== undefined && (
          <button
            type="button"
            data-testid={nextTestId}
            disabled={disabled || nextDisabled}
            onClick={onNext}
            className={`${NAV_BUTTON} bg-[var(--btnp)] text-[var(--btnpt)] hover:bg-[var(--btnp)]`}
          >
            {nextLabel ?? i18n.t("mobile.question.next")}
            {nextSuffix ?? ""}
          </button>
        )}
      </div>
    </div>
  );
}

export interface QuestionProgressProps {
  /** 当前题（1 起，与用户可见题号一致） */
  current: number;
  total: number;
  /** step =「第 x / y 题」；compact = 既有协议卡 `x／y` 形态 */
  format?: "step" | "compact";
  testId?: string;
  className?: string;
}

/** 题号 / 进度（统一卡头）。progressbar 语义供辅助技术读取当前题。
 *  单题（1/1）不渲染——「单题」进度条没有信息量（T14 复审 Minor 8）。 */
export function QuestionProgress({
  current,
  total,
  format = "step",
  testId = "question-step-progress",
  className = "",
}: QuestionProgressProps) {
  if (total <= 1) return null;
  const label =
    format === "compact"
      ? i18n.t("mobile.question.stepCompact", { current, total })
      : i18n.t("mobile.question.stepProgress", { current, total });
  return (
    <div
      data-testid={testId}
      role="progressbar"
      aria-label={label}
      aria-valuemin={1}
      aria-valuemax={Math.max(1, total)}
      aria-valuenow={Math.min(Math.max(1, current), Math.max(1, total))}
      className={`flex flex-wrap items-center gap-1.5 text-[11px] text-[var(--mut)] ${className}`}
    >
      <span className="font-medium">{label}</span>
      {total > 1 && (
        <span aria-hidden="true" className="flex flex-wrap items-center gap-0.5">
          {Array.from({ length: total }).map((_, i) => (
            <span
              key={`question-progress-dot-${i}`}
              data-filled={i < current ? "true" : undefined}
              className={`inline-block h-1.5 w-1.5 rounded-full ${
                i === current - 1 ? "bg-[var(--btnp)]" : "bg-[var(--btnp)]/25"
              }`}
            />
          ))}
        </span>
      )}
    </div>
  );
}

export type QuestionStatusTone = "waiting" | "error" | "warning" | "success" | "history" | "muted";

export interface QuestionStatusProps {
  tone: QuestionStatusTone;
  children: ReactNode;
  testId?: string;
  className?: string;
  /** 既有卡片把 data-stage / data-phase 挂在状态行上（迁移期保留） */
  dataAttributes?: Record<string, string | number | undefined>;
}

const STATUS_CLASS: Record<QuestionStatusTone, string> = {
  waiting: "text-amber-700 dark:text-amber-400",
  error: "text-rose-700 dark:text-rose-300",
  warning: "text-amber-700 dark:text-amber-400",
  success: "text-emerald-700 dark:text-emerald-400",
  history: "text-[var(--mut)]",
  muted: "text-[var(--mut)]",
};

/** 等待 / 失败 / 历史说明的统一反馈位（同一位置，不来回跳）。
 *  只有**实际反馈**（等待回执/失败/成功）进 live region；静态说明（muted/history）
 *  是普通段落，避免读屏把常驻文案当状态播报（T14 复审 Minor 9）。 */
export function QuestionStatus({
  tone,
  children,
  testId,
  className = "",
  dataAttributes,
}: QuestionStatusProps) {
  const role =
    tone === "error"
      ? "alert"
      : tone === "waiting" || tone === "warning" || tone === "success"
        ? "status"
        : undefined;
  return (
    <p
      data-testid={testId}
      data-tone={tone}
      role={role}
      {...Object.fromEntries(
        Object.entries(dataAttributes ?? {})
          .filter(([, value]) => value !== undefined)
          .map(([key, value]) => [`data-${key}`, value])
      )}
      className={`mt-1 text-xs ${STATUS_CLASS[tone]} ${className}`}
    >
      {children}
    </p>
  );
}
