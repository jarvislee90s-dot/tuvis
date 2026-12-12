/** CLI 统一的选项行（2026-10-28）：全宽、序号徽标、可选 `[✓]/[ ]` 勾选字形、
 * 粗标题 + 描述；选中态用中性强调环，与终端问答卡/审批卡同一视觉语言。
 *
 * T14（spec §8.2/§8.5）：新增 `marker` 形态——单选用圆形选择标记、多选用方形
 * 复选标记，选项标题与说明分两行；`number` 保留旧编号徽标（既有卡片迁移期不破）。
 * `aria-description` 让辅助技术感知输入类型（单选/多选），选中态仍由 aria-pressed
 * 表达。
 *
 * 不承载业务语义：多选勾选字形只在调用方确有 multiSelect 契约时传入；
 * 没有该契约的卡片不得伪造多选。 */
import i18n from "@/i18n";

export type QuestionChoiceMarker = "number" | "radio" | "checkbox";

export interface QuestionChoiceRowProps {
  index: number;
  label: string;
  description?: string;
  inlineDescription?: boolean;
  checked?: boolean;
  multiSelect?: boolean;
  /** 左侧标记形态：number=旧编号徽标；radio/checkbox=终端同形选择标记 */
  marker?: QuestionChoiceMarker;
  disabled?: boolean;
  testId?: string;
  /** 来源选项原值（协议卡提交需要原始 value；只作 DOM 数据锚，不参与渲染）。 */
  dataValue?: string;
  /** 额外 `data-*` 钩子：挂在**按钮本身**上，调用方的既有定位语义不变。 */
  dataAttributes?: Record<string, string | undefined>;
  onClick: () => void;
}

export default function QuestionChoiceRow({
  index,
  label,
  description,
  inlineDescription = false,
  checked = false,
  multiSelect = false,
  marker = "number",
  disabled = false,
  testId,
  dataValue,
  dataAttributes,
  onClick,
}: QuestionChoiceRowProps) {
  // 多选契约优先于 marker：没有 multiSelect 契约的调用方不得显示复选语义
  const markerKind: QuestionChoiceMarker = multiSelect && marker === "number" ? "checkbox" : marker;
  const inputTypeLabel = i18n.t(
    markerKind === "checkbox" || multiSelect
      ? "mobile.question.ariaMulti"
      : "mobile.question.ariaSingle"
  );
  return (
    <button
      type="button"
      data-testid={testId}
      {...Object.fromEntries(
        Object.entries(dataAttributes ?? {}).filter(([, value]) => value !== undefined)
      )}
      data-value={dataValue ?? dataAttributes?.["data-value"]}
      data-checked={checked ? "true" : undefined}
      data-marker={markerKind}
      aria-pressed={checked}
      aria-description={inputTypeLabel}
      disabled={disabled}
      onClick={onClick}
      className={`flex min-h-11 w-full items-start gap-2 rounded-lg border px-2.5 py-1.5 text-left text-sm focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--btnp)] disabled:opacity-40 ${
        checked
          ? "border-[var(--btnp)] bg-[var(--btnp)]/15 text-[var(--tx)] ring-1 ring-[var(--btnp)]"
          : "border-[var(--control-edge)] bg-[var(--btnp)]/5 text-[var(--tx)] hover:bg-[var(--btnp)]/10 dark:hover:bg-[var(--bub)]"
      }`}
    >
      {markerKind === "radio" ? (
        <span
          data-testid={testId ? `${testId}-marker` : "choice-marker-radio"}
          data-marker="radio"
          aria-hidden="true"
          className={`mt-0.5 inline-flex h-4 w-4 shrink-0 items-center justify-center rounded-full border-2 ${
            checked ? "border-[var(--btnp)]" : "border-[var(--mut)]"
          }`}
        >
          {checked && <span className="h-2 w-2 rounded-full bg-[var(--btnp)]" />}
        </span>
      ) : markerKind === "checkbox" ? (
        <span
          data-testid={testId ? `${testId}-marker` : "choice-marker-checkbox"}
          data-marker="checkbox"
          aria-hidden="true"
          className={`mt-0.5 inline-flex h-4 w-4 shrink-0 items-center justify-center rounded border-2 text-[10px] font-semibold ${
            checked
              ? "border-[var(--btnp)] bg-[var(--btnp)] text-[var(--btnpt)]"
              : "border-[var(--mut)]"
          }`}
        >
          {checked ? "✓" : ""}
        </span>
      ) : (
        <span
          aria-hidden="true"
          className="mt-0.5 inline-flex h-4 w-4 shrink-0 items-center justify-center rounded bg-[var(--btnp)]/15 text-[10px] font-semibold text-[var(--tx)]"
        >
          {index + 1}
        </span>
      )}
      {/* 题号：终端按数字选行，保留可见序号便于与终端对照（radio/checkbox 形态
          下不抢选择标记的位置，排在其后、弱化显示）。
          Named exception（T14 复审）：radio/checkbox 标记 + 题号 + 多选 `[✓]/[ ]`
          字形构成三个左指示——分别服务选择语义、终端行号对照与既有字形契约；
          合并会破坏既有测试/终端对照，本轮不重构。 */}
      {markerKind !== "number" && (
        <span aria-hidden="true" className="question-choice-secondary mt-0.5 font-mono text-[10px]">
          {index + 1}
        </span>
      )}
      {multiSelect && (
        <span aria-hidden="true" className="mt-0.5 mr-0.5 font-mono text-xs text-[var(--tx)]">
          {checked ? "[✓]" : "[ ]"}
        </span>
      )}
      <span className="min-w-0">
        <span className={inlineDescription ? "font-medium" : "block font-medium"}>{label}</span>
        {description && (
          <span
            className={
              inlineDescription
                ? "text-xs text-[var(--mut)]"
                : "question-choice-secondary mt-0.5 block text-xs"
            }
          >
            {inlineDescription && " "}
            {description}
          </span>
        )}
      </span>
    </button>
  );
}
