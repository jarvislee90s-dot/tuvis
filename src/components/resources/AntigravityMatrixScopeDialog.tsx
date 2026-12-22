import { useState } from "react";
import { useTranslation } from "react-i18next";
import { toast } from "sonner";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { formatInvokeError } from "@/lib/invokeError";
import { changeAntigravitySkill, notifyAntigravityChanged } from "@/lib/api/antigravity";
import type { AntigravityScope, AntigravitySource } from "@/types/antigravity";

interface AntigravityMatrixScopeDialogProps {
  open: boolean;
  skillDisplayName: string;
  source: AntigravitySource | null;
  canSkillWrite: boolean;
  loading: boolean;
  onClose: () => void;
  onRefresh: () => Promise<void>;
}

/** Skill 矩阵中点击 Antigravity 图标后弹出的作用域与状态操作弹窗（仅走专用受管复制 IPC）。 */
export function AntigravityMatrixScopeDialog({
  open,
  skillDisplayName,
  source,
  canSkillWrite,
  loading,
  onClose,
  onRefresh,
}: AntigravityMatrixScopeDialogProps) {
  const { t } = useTranslation();
  const [busy, setBusy] = useState(false);

  const runAction = async (
    op: "assign" | "sync" | "disable",
    scope?: AntigravityScope
  ): Promise<boolean> => {
    if (!source || busy) return false;
    setBusy(true);
    try {
      const report =
        op === "assign" && scope
          ? await changeAntigravitySkill({
              op: "assign",
              id: source.id,
              revision: source.revision,
              scope,
            })
          : op === "sync"
            ? await changeAntigravitySkill({
                op: "sync",
                id: source.id,
                revision: source.revision,
              })
            : await changeAntigravitySkill({
                op: "disable",
                id: source.id,
                revision: source.revision,
              });
      if (report.issues?.length) {
        toast.warning(t("resources.antigravity.syncIssues"), {
          description: report.issues
            .map((i) => `${i.extensionId}: ${formatInvokeError(`${i.code}: ${i.message}`, t)}`)
            .join("\n"),
        });
      } else {
        toast.success(t("resources.antigravity.actionDone"));
      }
      await onRefresh();
      notifyAntigravityChanged();
      return true;
    } catch (e) {
      toast.error(formatInvokeError(e, t));
      await onRefresh();
      return false;
    } finally {
      setBusy(false);
    }
  };

  const scopeLabel =
    source?.scope === "shared"
      ? t("resources.antigravity.sharedScope")
      : source?.scope === "cliOnly"
        ? t("resources.antigravity.cliOnlyScope")
        : t("resources.antigravity.unscoped");

  const bothConflict = !!source?.externalModified && !!source?.pendingSync;
  const blockedByConflict = !!source?.externalModified || !!source?.conflict;

  return (
    <Dialog open={open} onOpenChange={(next) => !next && onClose()}>
      <DialogContent className="max-w-md" data-testid="antigravity-matrix-scope-dialog">
        <DialogHeader>
          <DialogTitle className="text-sm">
            {t("resources.antigravity.matrixScopeDialogTitle")} — {skillDisplayName}
          </DialogTitle>
        </DialogHeader>

        {!source ? (
          <p className="text-muted-foreground text-xs">
            {loading ? t("common.loading") : t("resources.antigravity.noSkills")}
          </p>
        ) : (
          <div className="space-y-3 text-xs">
            <div className="flex flex-wrap items-center gap-1.5">
              <span className="text-muted-foreground">{scopeLabel}</span>
              {source.managed && (
                <span className="rounded bg-emerald-500/10 px-1.5 py-0.5 text-[10px] text-emerald-700">
                  {t("resources.antigravity.managed")}
                </span>
              )}
              {source.conflict && (
                <span className="rounded bg-red-500/10 px-1.5 py-0.5 text-[10px] text-red-600">
                  {bothConflict
                    ? t("resources.antigravity.bothConflict")
                    : t("resources.antigravity.conflict")}
                </span>
              )}
              {source.externalModified && (
                <span className="rounded bg-red-500/10 px-1.5 py-0.5 text-[10px] text-red-600">
                  {t("resources.antigravity.externalModified")}
                </span>
              )}
              {source.pendingSync && (
                <span className="rounded bg-amber-500/10 px-1.5 py-0.5 text-[10px] text-amber-700">
                  {t("resources.antigravity.pendingSync")}
                </span>
              )}
              {source.deployMissing && (
                <span className="rounded bg-orange-500/10 px-1.5 py-0.5 text-[10px] text-orange-700">
                  {t("resources.antigravity.deployMissing")}
                </span>
              )}
              {source.reloadRequired && (
                <span className="rounded bg-blue-500/10 px-1.5 py-0.5 text-[10px] text-blue-700">
                  {t("resources.antigravity.reloadRequired")}
                </span>
              )}
            </div>

            {!canSkillWrite && (
              <p className="rounded bg-amber-500/10 p-2 text-[11px] text-amber-700">
                {t("resources.antigravity.skillWriteDisabledHint")}
              </p>
            )}

            {blockedByConflict ? (
              <div className="space-y-2 rounded border border-red-500/30 bg-red-500/5 p-2.5">
                <p className="text-[11px] text-red-600">
                  {t("resources.antigravity.externalModifiedHint")}
                </p>
                <Button
                  size="sm"
                  variant="outline"
                  disabled={busy}
                  onClick={() => void onRefresh()}
                >
                  {t("resources.antigravity.recheck")}
                </Button>
              </div>
            ) : source.deployMissing ? (
              <div className="space-y-2 rounded border border-orange-500/30 bg-orange-500/5 p-2.5">
                <p className="text-[11px] text-orange-700">
                  {t("resources.antigravity.deployMissing")}
                </p>
                {source.sourceMissing && (
                  <p className="text-[11px] text-amber-700">
                    {t("resources.antigravity.sourceMissing")}
                  </p>
                )}
                {source.sourceUnreadable && (
                  <p className="text-[11px] text-amber-700">
                    {t("resources.antigravity.sourceUnreadable")}
                  </p>
                )}
                <div className="flex items-center gap-2">
                  <Button
                    size="sm"
                    variant="outline"
                    disabled={
                      !canSkillWrite || busy || source.sourceMissing || source.sourceUnreadable
                    }
                    onClick={async () => {
                      if (await runAction("sync")) onClose();
                    }}
                  >
                    {t("resources.antigravity.sync")}
                  </Button>
                  <Button
                    size="sm"
                    variant="destructive"
                    disabled={!canSkillWrite || busy}
                    onClick={async () => {
                      if (await runAction("disable")) onClose();
                    }}
                  >
                    {t("resources.antigravity.disable")}
                  </Button>
                </div>
              </div>
            ) : (
              <div className="space-y-2">
                {source.sourceMissing && (
                  <p className="rounded bg-amber-500/10 p-2 text-[11px] text-amber-700">
                    {t("resources.antigravity.sourceMissing")}
                  </p>
                )}
                {source.sourceUnreadable && (
                  <p className="rounded bg-amber-500/10 p-2 text-[11px] text-amber-700">
                    {t("resources.antigravity.sourceUnreadable")}
                  </p>
                )}
                <div className="rounded border p-2.5">
                  <div className="flex items-center justify-between gap-2">
                    <div>
                      <div className="font-medium">{t("resources.antigravity.sharedScope")}</div>
                      <div className="text-muted-foreground text-[11px]">
                        {source.scope === "cliOnly"
                          ? t("resources.antigravity.migrateAffectedCliToShared")
                          : t("resources.antigravity.affectedBoth")}
                      </div>
                    </div>
                    <Button
                      size="sm"
                      variant={source.scope === "shared" ? "default" : "outline"}
                      disabled={
                        !canSkillWrite ||
                        busy ||
                        source.scope === "shared" ||
                        source.sourceMissing ||
                        source.sourceUnreadable
                      }
                      onClick={async () => {
                        if (await runAction("assign", "shared")) onClose();
                      }}
                    >
                      {t("resources.antigravity.sharedScope")}
                    </Button>
                  </div>
                </div>

                <div className="rounded border p-2.5">
                  <div className="flex items-center justify-between gap-2">
                    <div>
                      <div className="font-medium">{t("resources.antigravity.cliOnlyScope")}</div>
                      <div className="text-muted-foreground text-[11px]">
                        {source.scope === "shared"
                          ? t("resources.antigravity.migrateAffectedSharedToCli")
                          : t("resources.antigravity.affectedCliOnly")}
                      </div>
                    </div>
                    <Button
                      size="sm"
                      variant={source.scope === "cliOnly" ? "default" : "outline"}
                      disabled={
                        !canSkillWrite ||
                        busy ||
                        source.scope === "cliOnly" ||
                        source.sourceMissing ||
                        source.sourceUnreadable
                      }
                      onClick={async () => {
                        if (await runAction("assign", "cliOnly")) onClose();
                      }}
                    >
                      {t("resources.antigravity.cliOnlyScope")}
                    </Button>
                  </div>
                </div>

                {source.managed && (
                  <div className="flex items-center gap-2 pt-1">
                    <Button
                      size="sm"
                      variant="outline"
                      disabled={
                        !canSkillWrite || busy || source.sourceMissing || source.sourceUnreadable
                      }
                      onClick={async () => {
                        if (await runAction("sync")) onClose();
                      }}
                    >
                      {t("resources.antigravity.sync")}
                    </Button>
                    <Button
                      size="sm"
                      variant="destructive"
                      disabled={!canSkillWrite || busy}
                      onClick={async () => {
                        if (await runAction("disable")) onClose();
                      }}
                    >
                      {t("resources.antigravity.disable")}
                    </Button>
                  </div>
                )}
              </div>
            )}
          </div>
        )}

        <DialogFooter>
          <Button size="sm" variant="ghost" onClick={onClose}>
            {t("common.cancel")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
