import { useCallback, useEffect, useRef, useState } from "react";
import { ChevronDown, ChevronRight } from "lucide-react";
import { ToolIcon } from "@/components/common/ToolIcon";
import { Button } from "@/components/ui/button";
import { Switch } from "@/components/ui/switch";
import { useAppTranslation } from "@/hooks/use-app-translation";
import { formatInvokeError } from "@/lib/invokeError";
import { cn } from "@/lib/utils";
import {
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
  const connected =
    bridge?.bridge?.attested === true || (roots?.loadState === "matched" && livePeerCount > 0);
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
              : outdated
                ? "outdated"
                : incomplete
                  ? "partial"
                  : !connected || roots?.loadState === "mismatch"
                    ? "pending"
                    : "ready";
  const statusText =
    state === "failed" && issue
      ? t("settings.openCodeNative.statusFailed", { reason: issue })
      : t(
          {
            failed: "settings.openCodeNative.statusReadFailed",
            loading: "settings.openCodeNative.statusLoading",
            off: "settings.openCodeNative.statusOff",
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
                {bridge && (
                  <p data-testid="opencode-bridge-status" className={SETTINGS_HINT}>
                    {!needsBridge
                      ? t("settings.openCodeNative.bridge.unsupported")
                      : connected
                        ? t("settings.openCodeNative.bridge.connected", {
                            pid: bridge.bridge?.peerPid ?? "?",
                          })
                        : integrity === "current"
                          ? t("settings.openCodeNative.bridge.installed")
                          : t("settings.openCodeNative.bridge.notInstalled")}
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
