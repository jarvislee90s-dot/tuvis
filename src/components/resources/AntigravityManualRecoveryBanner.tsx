import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import type { AntigravityMcpManualRecoveryInfo } from "@/lib/invokeError";

interface Props {
  recoveries: AntigravityMcpManualRecoveryInfo[];
  busy?: boolean;
  onConfirmChecked: (reviewed: AntigravityMcpManualRecoveryInfo[]) => void | Promise<void>;
}

export function AntigravityManualRecoveryBanner({ recoveries, busy, onConfirmChecked }: Props) {
  const { t } = useTranslation();
  if (recoveries.length === 0) return null;

  return (
    <div
      role="alert"
      data-testid="antigravity-mcp-manual-recovery"
      className="mb-2 space-y-2 rounded border border-red-500/40 bg-red-500/10 p-2.5 text-[11px] text-red-700 dark:text-red-300"
    >
      <div className="flex flex-wrap items-center justify-between gap-2 font-medium">
        <span>{t("resources.antigravity.manualRecoveryTitle")}</span>
        <Button
          size="sm"
          variant="outline"
          className="h-6 px-2 text-[10px]"
          disabled={busy}
          onClick={() => void onConfirmChecked(recoveries)}
        >
          {t("resources.antigravity.manualRecoveryConfirmChecked")}
        </Button>
      </div>
      <p>{t("resources.antigravity.manualRecoveryDesc")}</p>
      <p className="text-[10px] opacity-90">{t("resources.antigravity.manualRecoverySteps")}</p>
      <div className="space-y-1.5 font-mono text-[10px]">
        {recoveries.map((rec, idx) => (
          <div
            key={`${rec.target}|${rec.preserved}|${idx}`}
            className="bg-background/60 space-y-1 rounded border border-red-500/20 p-1.5"
          >
            <div className="flex items-center justify-between gap-2">
              <span className="truncate">
                {t("resources.antigravity.manualRecoveryTarget")}: {rec.target}
              </span>
              <Button
                size="sm"
                variant="outline"
                className="h-5 shrink-0 px-1.5 text-[10px]"
                onClick={() => void navigator.clipboard?.writeText(rec.target)}
              >
                {t("resources.antigravity.manualRecoveryCopy")}
              </Button>
            </div>
            <div className="flex items-center justify-between gap-2">
              <span className="truncate">
                {t("resources.antigravity.manualRecoveryPreserved")}: {rec.preserved}
              </span>
              <Button
                size="sm"
                variant="outline"
                className="h-5 shrink-0 px-1.5 text-[10px]"
                onClick={() => void navigator.clipboard?.writeText(rec.preserved)}
              >
                {t("resources.antigravity.manualRecoveryCopy")}
              </Button>
            </div>
          </div>
        ))}
      </div>
    </div>
  );
}
