import { useCallback, useEffect, useRef, useState } from "react";
import { ChevronDown, ChevronRight } from "lucide-react";
import { OpenCodeArchiveReview } from "@/components/common/OpenCodeArchiveReview";
import { ToolIcon } from "@/components/common/ToolIcon";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { useAppTranslation } from "@/hooks/use-app-translation";
import { formatInvokeError } from "@/lib/invokeError";
import { cn } from "@/lib/utils";
import {
  reviewOpenCodeRevokedArchive,
  getOpenCodeRemoteStatus,
  repairOpenCodeRemotePlugins,
  setOpenCodeRemoteEnabled,
  uninstallOpenCodeRemotePlugins,
  type OpenCodeRemoteStatus,
} from "@/lib/api/remote";
import { SETTINGS_CARD_TITLE, SETTINGS_FIELD, SETTINGS_HINT } from "./typography";

const PANEL_ID = "opencode-native-details-panel";
const ADVANCED_ID = "opencode-remote-advanced-panel";

export function OpenCodeNativeSection() {
  const { t } = useAppTranslation();
  const [expanded, setExpanded] = useState(false);
  const [advanced, setAdvanced] = useState(false);
  const [view, setView] = useState<OpenCodeRemoteStatus | null>(null);
  const [queryFailed, setQueryFailed] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const requestRef = useRef(0);
  const refresh = useCallback(async () => {
    const request = ++requestRef.current;
    try {
      const next = await getOpenCodeRemoteStatus();
      if (request !== requestRef.current) return;
      setView(next);
      setQueryFailed(false);
    } catch {
      if (request === requestRef.current) setQueryFailed(true);
    }
  }, []);

  useEffect(() => {
    void refresh();
    return () => {
      requestRef.current += 1;
    };
  }, [refresh]);

  const run = async (operation: () => Promise<OpenCodeRemoteStatus>) => {
    if (busy) return;
    const request = ++requestRef.current;
    setBusy(true);
    setActionError(null);
    try {
      const next = await operation();
      if (request === requestRef.current) {
        setView(next);
        setQueryFailed(false);
      }
    } catch (error) {
      if (request === requestRef.current) {
        setActionError(error instanceof Error ? error.message : formatInvokeError(error, t));
        await refresh();
      }
    } finally {
      setBusy(false);
    }
  };

  const roots = typeof view?.observer === "object" ? view.observer : null;
  const observer = typeof view?.observer === "string" ? view.observer : roots?.status;
  const bridge = view?.bridge;
  const install = bridge?.install;
  const integrity =
    install?.integrity ??
    (install?.pluginInstalled && install.configRegistered ? "current" : "missing");
  const needsBridge = bridge?.bridgeManagementSupported ?? bridge?.nativePlatformSupported ?? false;
  const unreadable = view !== null && (!observer || (needsBridge && integrity === "unreadable"));
  const conflict = observer === "conflict" || (needsBridge && integrity === "conflict");
  const outdated = observer === "outdated" || (needsBridge && integrity === "outdated");
  const incomplete = observer !== "current" || (needsBridge && integrity !== "current");
  // 插件连上不代表任意会话可写。Windows 的 PID 只证明观察到桥进程。
  const livePeerCount = bridge?.bridge?.livePeerCount ?? (bridge?.bridge?.peerPid != null ? 1 : 0);
  const v1UpgradeRequired = bridge?.bridge?.v1UpgradeRequired === true;
  const connected =
    !v1UpgradeRequired &&
    (bridge?.bridge?.attested === true || (roots?.loadState === "matched" && livePeerCount > 0));
  const consumerReady = bridge?.generationReady;
  const pendingReason = !bridge?.bridge
    ? t("settings.openCodeNative.bridge.stopped")
    : !connected && livePeerCount === 0
      ? t("settings.openCodeNative.bridge.noHandshake")
      : roots?.loadState === "mismatch"
        ? t("settings.openCodeNative.observer.restart")
        : consumerReady === false
          ? t("settings.openCodeNative.bridge.consumerPending")
          : t("settings.openCodeNative.observer.unknownLoad");
  const enabled = view?.enabled === true;
  const issue = actionError ?? view?.issues?.[0];
  const state =
    queryFailed || issue
      ? "failed"
      : view === null
        ? "loading"
        : !enabled
          ? "off"
          : unreadable
            ? "failed"
            : conflict
              ? "conflict"
              : outdated || (needsBridge && v1UpgradeRequired)
                ? "outdated"
                : incomplete
                  ? "partial"
                  : !connected ||
                      roots?.loadState === "mismatch" ||
                      consumerReady === false ||
                      (consumerReady !== undefined && roots?.loadState !== "matched")
                    ? "pending"
                    : "ready";
  const statusText =
    state === "pending" && needsBridge
      ? pendingReason
      : state === "failed" && issue
        ? t("settings.openCodeNative.statusFailed", { reason: issue })
        : state === "outdated" && needsBridge && v1UpgradeRequired
          ? t("settings.openCodeNative.bridge.v1UpgradeRequired")
          : t(
              {
                failed: "settings.openCodeNative.statusReadFailed",
                loading: "settings.openCodeNative.statusLoading",
                off:
                  view?.preferenceSet === false
                    ? "settings.openCodeNative.statusUnset"
                    : "settings.openCodeNative.statusOff",
                conflict: "settings.openCodeNative.statusConflict",
                outdated: "settings.openCodeNative.statusOutdated",
                partial: "settings.openCodeNative.statusPartial",
                pending: "settings.openCodeNative.statusPending",
                ready: "settings.openCodeNative.statusReady",
              }[state]
            );
  const showRepair = enabled && !queryFailed && !unreadable && (incomplete || !!issue);
  const showRemove =
    !queryFailed &&
    !unreadable &&
    ((!!observer && observer !== "absent") ||
      !!install?.configRegistered ||
      !!install?.pluginInstalled);
  const recheck = () => {
    setActionError(null);
    void refresh();
  };

  return (
    <section
      data-tool-card="opencode"
      className="mt-2 overflow-hidden rounded-xl border"
      aria-busy={busy}
    >
      <h3 className={`${SETTINGS_CARD_TITLE} bg-muted/40 flex items-center`}>
        <button
          type="button"
          data-testid="opencode-native-details-toggle"
          aria-expanded={expanded}
          aria-controls={PANEL_ID}
          onClick={() => setExpanded((value) => !value)}
          className="hover:bg-muted flex w-full items-center gap-2 px-4 py-2.5 text-left"
        >
          <ToolIcon toolId="opencode" size={18} />
          <span>{t("settings.openCodeNative.masterTitle")}</span>
          <span
            data-testid="opencode-native-status"
            data-state={state}
            role={state === "failed" ? "alert" : undefined}
            className={cn(
              SETTINGS_HINT,
              "ml-auto min-w-0 truncate font-normal",
              state === "failed" && "text-rose-600 dark:text-rose-400"
            )}
          >
            {statusText}
          </span>
          {expanded ? (
            <ChevronDown size={16} className="flex-none" aria-hidden />
          ) : (
            <ChevronRight size={16} className="flex-none" aria-hidden />
          )}
        </button>
      </h3>

      {expanded && (
        <div
          id={PANEL_ID}
          data-testid="opencode-native-details"
          role="region"
          aria-label={t("settings.openCodeNative.title")}
          className="space-y-3 border-t p-4"
        >
          <div className="flex items-center justify-between gap-3">
            <span className={SETTINGS_FIELD}>{t("settings.openCodeNative.masterTitle")}</span>
            <Switch
              data-testid="opencode-remote-toggle"
              aria-label={t("settings.openCodeNative.masterTitle")}
              checked={enabled}
              disabled={busy || view === null || (!enabled && queryFailed)}
              onCheckedChange={(checked) => void run(() => setOpenCodeRemoteEnabled(checked))}
            />
          </div>
          <OpenCodeArchiveReview
            key={JSON.stringify([enabled, busy, observer, integrity, consumerReady])}
            request={reviewOpenCodeRevokedArchive}
            onArchived={refresh}
          />
          {needsBridge && v1UpgradeRequired && (
            <p
              data-testid="opencode-bridge-v1-upgrade"
              role="alert"
              className={cn(SETTINGS_HINT, "text-amber-600 dark:text-amber-400")}
            >
              {t("settings.openCodeNative.bridge.v1UpgradeRequired")}
            </p>
          )}
          {showRepair && (
            <p className={SETTINGS_HINT}>{t("settings.openCodeNative.repairImpact")}</p>
          )}
          <div className="flex flex-wrap items-center gap-2">
            {showRepair && (
              <Button
                size="sm"
                data-testid="opencode-remote-repair"
                disabled={busy}
                onClick={() => void run(repairOpenCodeRemotePlugins)}
              >
                {t("settings.openCodeNative.repair")}
              </Button>
            )}
            {(queryFailed || unreadable) && (
              <Button size="sm" variant="outline" disabled={busy} onClick={recheck}>
                {t("common.retry")}
              </Button>
            )}
            {showRemove && (
              <Button
                size="sm"
                variant="ghost"
                data-testid="opencode-remote-uninstall"
                disabled={busy}
                onClick={() => void run(uninstallOpenCodeRemotePlugins)}
              >
                {t("settings.openCodeNative.remove")}
              </Button>
            )}
            <Button
              type="button"
              size="sm"
              variant="ghost"
              data-testid="opencode-remote-advanced"
              aria-expanded={advanced}
              aria-controls={ADVANCED_ID}
              onClick={() => setAdvanced((value) => !value)}
            >
              {t("settings.openCodeNative.advanced")}
            </Button>
          </div>

          {advanced && (
            <div id={ADVANCED_ID} className="space-y-3 border-t pt-3">
              <div className="space-y-1" data-testid="opencode-observer">
                <h4 className={SETTINGS_FIELD}>{t("settings.openCodeNative.observer.title")}</h4>
                {roots?.loadState !== "mismatch" && (
                  <p data-testid="opencode-observer-load" className={SETTINGS_HINT}>
                    {queryFailed || !roots?.loadState || roots.loadState === "unobserved"
                      ? t("settings.openCodeNative.observer.unknownLoad")
                      : roots.loadState === "matched"
                        ? t("settings.openCodeNative.observer.matched")
                        : t("settings.openCodeNative.observer.restart")}
                  </p>
                )}
                {observer && (
                  <p data-testid="opencode-observer-status" className={SETTINGS_HINT}>
                    {t(`settings.openCodeNative.observer.${observer}`)}
                  </p>
                )}
                {roots && (
                  <>
                    <p data-testid="opencode-observer-install-root" className={SETTINGS_HINT}>
                      {t("settings.openCodeNative.observer.installRoot", {
                        root: roots.installRoot,
                      })}
                    </p>
                    <p
                      data-testid="opencode-observer-loaded-roots"
                      data-observed={!queryFailed && roots.loadedRoots.length > 0}
                      className={SETTINGS_HINT}
                    >
                      {!queryFailed && roots.loadedRoots.length > 0
                        ? t("settings.openCodeNative.observer.loadedRoots", {
                            roots: roots.loadedRoots.join(", "),
                          })
                        : t("settings.openCodeNative.observer.noLoadedRoots")}
                    </p>
                    {roots.loadState === "mismatch" && (
                      <p data-testid="opencode-observer-restart" className={SETTINGS_HINT}>
                        {t("settings.openCodeNative.observer.restart")}
                      </p>
                    )}
                    {roots.loadState === "unobserved" &&
                      (observer === "current" || observer === "outdated") && (
                        <p data-testid="opencode-observer-awaiting-load" className={SETTINGS_HINT}>
                          {t("settings.openCodeNative.observer.awaitingLoad")}
                        </p>
                      )}
                  </>
                )}
              </div>
              <div className="space-y-1" data-testid="opencode-bridge">
                <h4 className={SETTINGS_FIELD}>{t("settings.openCodeNative.bridge.title")}</h4>
                <p className={SETTINGS_HINT}>{t("settings.openCodeNative.bridge.description")}</p>
                <div data-testid="opencode-bridge-status">
                  {bridge && needsBridge && !queryFailed && (
                    <>
                      <p className={SETTINGS_HINT} data-testid="opencode-bridge-assets">
                        {integrity === "current"
                          ? t("settings.openCodeNative.bridge.installed")
                          : integrity === "missing"
                            ? t("settings.openCodeNative.bridge.notInstalled")
                            : integrity === "unreadable"
                              ? t("settings.openCodeNative.statusReadFailed")
                              : integrity === "conflict"
                                ? t("settings.openCodeNative.statusConflict")
                                : integrity === "outdated"
                                  ? t("settings.openCodeNative.statusOutdated")
                                  : t("settings.openCodeNative.statusPartial")}
                      </p>
                      <p className={SETTINGS_HINT} data-testid="opencode-bridge-listener">
                        {bridge.bridge
                          ? t("settings.openCodeNative.bridge.listening")
                          : t("settings.openCodeNative.bridge.stopped")}
                      </p>
                      <p className={SETTINGS_HINT} data-testid="opencode-bridge-consumer">
                        {consumerReady === undefined
                          ? t("settings.openCodeNative.bridge.consumerUnknown")
                          : consumerReady
                            ? t("settings.openCodeNative.bridge.consumerReady")
                            : t("settings.openCodeNative.bridge.consumerPending")}
                      </p>
                      <p className={SETTINGS_HINT}>
                        {t("settings.openCodeNative.bridge.sessionWriteStatus")}
                      </p>
                    </>
                  )}
                  {bridge && !queryFailed && (
                    <p data-testid="opencode-bridge-handshake" className={SETTINGS_HINT}>
                      {!needsBridge
                        ? t("settings.openCodeNative.bridge.unsupported")
                        : v1UpgradeRequired
                          ? t("settings.openCodeNative.bridge.v1UpgradeRequired")
                          : livePeerCount > 0
                            ? livePeerCount === 1 && bridge.bridge?.peerPid != null
                              ? t("settings.openCodeNative.bridge.connected", {
                                  pid: bridge.bridge.peerPid,
                                })
                              : t("settings.openCodeNative.bridge.connectedCount", {
                                  count: livePeerCount,
                                })
                            : t("settings.openCodeNative.bridge.noHandshake")}
                    </p>
                  )}
                </div>
                {bridge && !queryFailed && needsBridge && livePeerCount > 0 && (
                  <p data-testid="opencode-bridge-peer-count" className={SETTINGS_HINT}>
                    {t("settings.openCodeNative.bridge.peerCount", { count: livePeerCount })}
                  </p>
                )}
                {bridge?.reloadError && needsBridge && (
                  <p data-testid="opencode-bridge-reload-warning" className={SETTINGS_HINT}>
                    {t("settings.openCodeNative.bridge.reloadPending")}
                  </p>
                )}
              </div>
              <Button
                size="sm"
                variant="outline"
                data-testid="opencode-native-recheck"
                disabled={busy}
                onClick={recheck}
              >
                {t("settings.openCodeNative.bridge.recheck")}
              </Button>
            </div>
          )}
        </div>
      )}
    </section>
  );
}
