// 任务 11-A：Codex App 待决卡片只读展示 + 极窄 Stop 自然语言逃生入口。
// 绝不渲染任何提交、选项点击、允许或批准按钮。
import { useTranslation } from "react-i18next";
import type { PendingCardSnapshot, StopEscapeInfo } from "./codexIpcApi";

export interface CodexReadonlyPendingCardProps {
  cards: PendingCardSnapshot[];
  stopEscape?: StopEscapeInfo;
  stopping?: boolean;
  onStopEscape?: () => void;
}

export function CodexReadonlyPendingCard({
  cards,
  stopEscape,
  stopping = false,
  onStopEscape,
}: CodexReadonlyPendingCardProps) {
  const { t } = useTranslation();
  if (cards.length === 0) return null;

  const canStop =
    stopEscape?.available === true &&
    (stopEscape.channel === "desktop_ipc" || stopEscape.channel === "narrow_ui_stop");
  const requiresAx = stopEscape?.requiresAxPermission === true;

  const disableReasonKey = requiresAx
    ? "mobile.codex.readonlyPending.disabledAxPermission"
    : stopEscape?.reasonCode === "ambiguous_window"
      ? "mobile.codex.readonlyPending.disabledAmbiguousWindow"
      : stopEscape?.reasonCode === "stop_button_ambiguous"
        ? "mobile.codex.readonlyPending.disabledAmbiguousButton"
        : "mobile.codex.readonlyPending.disabledUnavailable";

  return (
    <section
      className="mx-3 mb-2 space-y-2 rounded-xl border border-amber-500/40 bg-amber-500/10 p-3 text-sm"
      data-testid="codex-readonly-pending-card"
    >
      <p className="text-xs font-medium text-amber-800 dark:text-amber-200">
        {t("mobile.codex.readonlyPending.notice")}
      </p>

      {cards.map((card) => (
        <div
          key={card.id}
          className="space-y-1.5 rounded-lg border border-black/10 bg-white/70 p-2.5 dark:border-white/10 dark:bg-zinc-900/70"
          data-testid={`codex-readonly-pending-item-${card.kind}`}
        >
          <div className="text-xs font-semibold uppercase tracking-wide text-zinc-600 dark:text-zinc-300">
            {card.kind === "question"
              ? t("mobile.codex.readonlyPending.kindQuestion")
              : card.kind === "plan"
                ? t("mobile.codex.readonlyPending.kindPlan")
                : t("mobile.codex.readonlyPending.kindApproval")}
          </div>

          <div className="whitespace-pre-wrap break-words text-sm text-zinc-900 dark:text-zinc-100">
            {card.prompt}
          </div>

          {card.options && card.options.length > 0 && (
            <ul className="space-y-1 pl-4 text-xs text-zinc-700 list-disc dark:text-zinc-300">
              {card.options.map((opt, idx) => (
                <li key={`${card.id}-opt-${idx}`}>
                  <span className="font-medium">{opt.label}</span>
                  {opt.description ? (
                    <span className="text-zinc-500 dark:text-zinc-400"> — {opt.description}</span>
                  ) : null}
                </li>
              ))}
            </ul>
          )}

          {card.allowsFreeInput && (
            <p className="text-[11px] text-zinc-500 dark:text-zinc-400">
              {t("mobile.codex.readonlyPending.freeInputHint")}
            </p>
          )}

          {card.kind === "approval_notice" && (
            <p
              className="rounded-md border border-red-500/40 bg-red-500/10 px-2 py-1 text-xs font-medium text-red-700 dark:text-red-300"
              data-testid="codex-readonly-approval-warning"
            >
              {t("mobile.codex.readonlyPending.approvalWarning")}
            </p>
          )}
        </div>
      ))}

      <div className="flex flex-col gap-1.5 pt-1">
        <button
          type="button"
          className="rounded-lg bg-orange-600 px-3 py-2 text-xs font-medium text-white transition hover:bg-orange-700 disabled:cursor-not-allowed disabled:opacity-50"
          disabled={!canStop || stopping || !onStopEscape}
          onClick={onStopEscape}
          data-testid="codex-readonly-stop-escape-btn"
        >
          {stopping
            ? t("mobile.codex.readonlyPending.stopping")
            : t("mobile.codex.readonlyPending.stopEscapeButton")}
        </button>
        {!canStop && (
          <p className="text-[11px] text-zinc-600 dark:text-zinc-400">
            {t(disableReasonKey)}
          </p>
        )}
      </div>
    </section>
  );
}
