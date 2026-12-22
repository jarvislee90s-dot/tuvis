import { useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import { Card, CardAction, CardContent, CardHeader, CardTitle } from "@/components/ui/card";
import { refreshAntigravityQuota } from "@/lib/api/antigravity";
import type { AntigravityQuotaSnapshot } from "@/types/antigravity";

const errors = ["missing", "unsupported", "signedOut", "denied", "timeout", "invalid"] as const;

export function AntigravityQuota() {
  const { t, i18n } = useTranslation();
  const [quota, setQuota] = useState<AntigravityQuotaSnapshot>();
  const [updatedAt, setUpdatedAt] = useState<number>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<(typeof errors)[number] | "failed">();
  const localTime = (ms: number) => new Date(ms).toLocaleString(i18n.language);
  async function refresh() {
    setQuota(undefined);
    setError(undefined);
    setBusy(true);
    try {
      const data = await refreshAntigravityQuota();
      setUpdatedAt(data.updatedAt);
      setQuota(data);
    } catch (reason) {
      setError(errors.find((code) => code === reason) ?? "failed");
    } finally {
      setBusy(false);
    }
  }
  return (
    <Card className="gap-3 py-4">
      <CardHeader className="gap-1 px-4">
        <CardTitle>{t("antigravityQuota.title")}</CardTitle>
        <p className="text-muted-foreground text-xs">{t("antigravityQuota.hint")}</p>
        <CardAction>
          <Button size="sm" variant="outline" disabled={busy} onClick={refresh}>
            {t(busy ? "antigravityQuota.busy" : "antigravityQuota.refresh")}
          </Button>
        </CardAction>
      </CardHeader>
      {(updatedAt || error) && (
        <CardContent aria-live="polite" className="space-y-2 px-4 text-xs">
          {error && <p role="alert">{t(`antigravityQuota.${error}`)}</p>}
          {quota?.groups.map((group) => (
            <section key={group.name} className="space-y-1 border-t pt-2">
              <h4 className="font-medium">{group.name}</h4>
              {group.models.length > 0 && (
                <p className="text-muted-foreground">{group.models.join(" · ")}</p>
              )}
              {group.buckets.map((bucket) => (
                <div
                  key={bucket.window}
                  className="flex flex-wrap items-center gap-x-4 gap-y-1 tabular-nums"
                >
                  <span className="min-w-16">
                    {bucket.window === "weekly"
                      ? t("antigravityQuota.weekly")
                      : bucket.window === "5h"
                        ? t("antigravityQuota.fiveHours")
                        : bucket.window}
                  </span>
                  <span>
                    {t("antigravityQuota.remaining", {
                      percent: bucket.remainingFraction.toLocaleString(i18n.language, {
                        style: "percent",
                        maximumFractionDigits: 2,
                      }),
                    })}
                  </span>
                  {bucket.resetTime !== null && (
                    <span className="text-muted-foreground">
                      {t("antigravityQuota.reset", { time: localTime(bucket.resetTime) })}
                    </span>
                  )}
                </div>
              ))}
            </section>
          ))}
          {updatedAt && (
            <p className="text-muted-foreground">
              {t("antigravityQuota.updated", { time: localTime(updatedAt) })}
            </p>
          )}
        </CardContent>
      )}
    </Card>
  );
}
