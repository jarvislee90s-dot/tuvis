import { Check, Copy, AlertTriangle, X } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import type { CleanupWarningInfo } from "@/lib/invokeError";

interface AntigravityCleanupWarningsBannerProps {
  warnings: CleanupWarningInfo[];
  onDismiss?: () => void;
}

export function AntigravityCleanupWarningsBanner({
  warnings,
  onDismiss,
}: AntigravityCleanupWarningsBannerProps) {
  const { t } = useTranslation();
  const [copiedIdx, setCopiedIdx] = useState<number | null>(null);

  if (warnings.length === 0) return null;

  const copyPath = async (path: string, idx: number) => {
    try {
      await navigator.clipboard.writeText(path);
      setCopiedIdx(idx);
      setTimeout(() => setCopiedIdx((cur) => (cur === idx ? null : cur)), 1500);
    } catch {
      // 忽略剪贴板权限错误，路径已在页面直接展示
    }
  };

  return (
    <div
      data-testid="antigravity-cleanup-warnings"
      className="space-y-2 rounded-xl border border-amber-500/40 bg-amber-500/10 p-3 text-xs text-amber-950 dark:text-amber-100"
    >
      <div className="flex items-center justify-between gap-2">
        <div className="flex items-center gap-2 font-medium">
          <AlertTriangle className="h-4 w-4 shrink-0 text-amber-600 dark:text-amber-400" />
          <span>{t("resources.antigravity.cleanupResidueTitle")}</span>
        </div>
        {onDismiss && (
          <Button
            type="button"
            variant="ghost"
            size="sm"
            className="h-6 px-2 text-xs"
            onClick={onDismiss}
            aria-label={t("common.close")}
          >
            <X className="h-3.5 w-3.5" />
          </Button>
        )}
      </div>

      <ul className="space-y-2">
        {warnings.map((w, idx) => (
          <li
            key={`${w.extensionId}:${w.operation}:${w.residuePath}:${idx}`}
            className="bg-background/70 space-y-1 rounded-lg border border-amber-500/25 p-2"
          >
            <div className="font-medium">
              {w.businessCommitted
                ? t("resources.antigravity.cleanupResidueCommitted", {
                    id: w.extensionId,
                    operation: w.operation,
                  })
                : t("resources.antigravity.cleanupResiduePending", {
                    id: w.extensionId,
                    operation: w.operation,
                  })}
            </div>
            <div className="flex flex-wrap items-center justify-between gap-2">
              <code
                data-testid="cleanup-residue-path"
                className="text-foreground font-mono text-[11px] break-all select-all"
              >
                {w.residuePath}
              </code>
              {w.residuePath && (
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  className="h-6 shrink-0 px-2 text-[11px]"
                  onClick={() => void copyPath(w.residuePath, idx)}
                >
                  {copiedIdx === idx ? (
                    <>
                      <Check className="mr-1 h-3 w-3" />
                      {t("resources.antigravity.copied")}
                    </>
                  ) : (
                    <>
                      <Copy className="mr-1 h-3 w-3" />
                      {t("resources.antigravity.copyPath")}
                    </>
                  )}
                </Button>
              )}
            </div>
            <div className="text-muted-foreground text-[11px] break-all">{w.reason}</div>
          </li>
        ))}
      </ul>
    </div>
  );
}
