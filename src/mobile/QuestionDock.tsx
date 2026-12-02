import { useId, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";

export default function QuestionDock({
  pendingKey,
  testId,
  controlPrefix,
  children,
}: {
  pendingKey: string | null;
  testId: string;
  controlPrefix: string;
  children: ReactNode;
}) {
  const { t } = useTranslation();
  const id = useId();
  const [openedKey, setOpenedKey] = useState<string | null>(null);
  const open = pendingKey !== null && openedKey === pendingKey;
  const opener = useRef<HTMLButtonElement>(null);
  const close = useRef<HTMLButtonElement>(null);
  const wasOpen = useRef(false);

  useLayoutEffect(() => {
    if (openedKey !== null && openedKey !== pendingKey) setOpenedKey(null);
  }, [openedKey, pendingKey]);

  useLayoutEffect(() => {
    if (open) close.current?.focus({ preventScroll: true });
    else if (wasOpen.current) opener.current?.focus({ preventScroll: true });
    wasOpen.current = open;
  }, [open]);

  const controlClass =
    "self-end rounded-full border border-[var(--control-edge)] bg-[var(--control-fill)] px-2.5 py-1 text-xs text-[var(--tx)]";
  return (
    <>
      {pendingKey !== null && (
        <button
          ref={opener}
          type="button"
          data-testid={`${controlPrefix}-toggle`}
          aria-expanded={open}
          aria-controls={id}
          hidden={open}
          onClick={() => setOpenedKey(pendingKey)}
          className={controlClass}
        >
          {t("mobile.detail.questionSheetExpand")}
        </button>
      )}
      <div
        id={id}
        data-testid={testId}
        data-question-sheet={open ? "true" : "false"}
        role={open ? "dialog" : undefined}
        aria-label={open ? t("mobile.detail.questionSheetTitle") : undefined}
        onKeyDown={
          open
            ? (event) => {
                if (event.key !== "Escape" || event.defaultPrevented) return;
                event.stopPropagation();
                setOpenedKey(null);
              }
            : undefined
        }
        className={
          open
            ? "fixed inset-x-0 bottom-0 z-[70] flex max-h-[60dvh] flex-col gap-2 overflow-hidden rounded-t-2xl border-t border-[var(--stroke)] bg-[var(--pg)] px-3 pt-2 pb-3 shadow-[0_-9px_26px_var(--glass-shade)]"
            : "flex max-h-[35dvh] shrink-0 flex-col gap-2 overflow-y-auto"
        }
      >
        {open && (
          <button
            ref={close}
            type="button"
            data-testid={`${controlPrefix}-close`}
            onClick={() => setOpenedKey(null)}
            className={`shrink-0 ${controlClass}`}
          >
            {t("mobile.detail.questionSheetClose")}
          </button>
        )}
        <div className={open ? "question-sheet-content" : "contents"}>{children}</div>
      </div>
    </>
  );
}
