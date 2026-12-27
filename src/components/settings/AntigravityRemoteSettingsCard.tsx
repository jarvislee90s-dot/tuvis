import { useCallback, useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { antigravityDeviceOptions, type PairedDevice } from "./antigravityDeviceOptions";
import { AntigravityApprovalSetup } from "./AntigravityApprovalSetup";
import { ToolConfigCard } from "@/components/settings/ToolConfigCard";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { remoteDevices } from "@/lib/api/remote";
import {
  changeAntigravityTarget,
  listAntigravityInstances,
  openAntigravityOfficial,
  readAgyCliSetup,
  configureAgyCli,
  restoreAgyCliConfig,
  repairAgyCliConfig,
  readAgyDevTest,
  setAgyDevTest,
  type AgyCliSetupStatus,
  type AgyDevTestState,
} from "@/lib/api/antigravity";
import type { AntigravityRemoteInstance } from "@/types/antigravity";

import { useSectionRead, failed, type ReadState } from "./useSectionRead";

function InstancePanel({
  saved,
  state,
  onExpand,
  refresh,
  writing,
  save,
}: {
  saved?: AntigravityRemoteInstance;
  state: ReadState;
  onExpand: () => void;
  refresh: () => void;
  writing: boolean;
  save: (url: string | null) => Promise<void>;
}) {
  const { t } = useTranslation();
  const [draft, setDraft] = useState("");
  const [editing, setEditing] = useState(false);
  const [opening, setBusy] = useState(false);
  const busy = opening || writing || state === "loading" || failed(state);
  const [error, setError] = useState<"invalid" | "failed">();

  // ToolConfigCard 折叠时卸载本面板，读取和请求序号保留在外层。
  useEffect(() => {
    onExpand();
  }, [onExpand]);

  async function change(url: string | null) {
    setError(undefined);
    try {
      await save(url);
      setDraft("");
      setEditing(false);
    } catch (e) {
      setError(e === "invalid" ? "invalid" : "failed");
    }
  }

  async function open() {
    setBusy(true);
    setError(undefined);
    try {
      await openAntigravityOfficial();
    } catch {
      setError("failed");
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="space-y-3 text-sm" aria-busy={busy}>
      <p className="font-medium">{t("antigravityRemote.entryTitle")}</p>
      {state === "ready" && saved && !editing ? (
        <div className="flex items-center justify-between gap-2">
          <p
            data-testid="agy-official-saved"
            className="text-muted-foreground min-w-0 truncate font-mono text-xs"
          >
            {saved.officialUrl}
          </p>
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={busy}
            onClick={() => setEditing(true)}
          >
            {t("antigravityRemote.edit")}
          </Button>
        </div>
      ) : (
        <>
          {!writing && state === "empty" && (
            <p className="text-muted-foreground text-xs">{t("antigravityRemote.none")}</p>
          )}
          {(writing || state === "loading") && (
            <p role="status">{t("antigravityRemote.state.unchecked")}</p>
          )}
          <Input
            type="password"
            autoComplete="off"
            spellCheck={false}
            aria-label={t("antigravityRemote.url")}
            placeholder={t("antigravityRemote.url")}
            disabled={busy}
            value={draft}
            onChange={(e) => {
              setDraft(e.target.value);
              setError(undefined);
            }}
          />
        </>
      )}
      <div className="flex flex-wrap gap-2">
        {(editing || !saved) && (
          <Button
            type="button"
            size="sm"
            disabled={busy || !draft}
            onClick={() => void change(draft)}
          >
            {t("antigravityRemote.save")}
          </Button>
        )}
        {editing && (
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={busy}
            onClick={() => {
              setEditing(false);
              setDraft("");
              setError(undefined);
            }}
          >
            {t("antigravityRemote.cancel")}
          </Button>
        )}
        <Button type="button" variant="outline" size="sm" disabled={busy || !saved} onClick={open}>
          {t("antigravityRemote.open")}
        </Button>
        <Button
          type="button"
          variant="outline"
          size="sm"
          disabled={busy || !saved}
          onClick={() => change(null)}
        >
          {t("antigravityRemote.remove")}
        </Button>
      </div>
      {failed(state) && (
        <div role="status">
          {t(`antigravityRemote.state.${state}`)}
          <Button type="button" variant="outline" size="sm" onClick={() => void refresh()}>
            {t("antigravityRemote.takeover.recheck")}
          </Button>
        </div>
      )}
      {error && (
        <p className="text-destructive text-xs" role="alert">
          {t(`antigravityRemote.${error}`)}
        </p>
      )}
    </div>
  );
}

/** 统一状态判断（R3 Task 21）：同一功能只从同一份后端状态派生「未开启 / 已配置 / 可用 / 需要处理」，
 * 不并列两套控制或技术诊断。 */
function configIncomplete(status: AgyCliSetupStatus): boolean {
  return (
    status.configIntegrity === "incomplete" ||
    status.statusline !== "managed" ||
    status.listener === "missing" ||
    status.listener === "versionMismatch" ||
    status.listener === "notExecutable"
  );
}

function takeoverChecked(status: AgyCliSetupStatus | undefined): boolean {
  if (!status) return false;
  if (typeof status.takeoverEnabled === "boolean") return status.takeoverEnabled;
  return status.shared === "auto-start" || status.shared === "attach";
}

function setupState(
  status: AgyCliSetupStatus | undefined,
  _devEnabled: boolean
):
  | "unchecked"
  | "disabled"
  | "needsAction"
  | "ready"
  | "configured"
  | "connecting"
  | "windowBeforeConfig"
  | "observerNoRecord" {
  if (!status) return "unchecked";
  if (!takeoverChecked(status)) return "disabled";
  if (configIncomplete(status)) return "needsAction";
  if (status.window === "verified" && status.peer === "connected" && status.body === "readable")
    return "ready";
  if (status.window === "unverified" && status.sendReason === "frame_waiting") return "connecting";
  if (status.window === "unverified" && status.sendReason === "window_before_config")
    return "windowBeforeConfig";
  if (status.window === "unverified" && status.sendReason === "observer_no_record")
    return "observerNoRecord";
  return "configured";
}

export function AntigravityRemoteSettingsCard() {
  const { t, i18n } = useTranslation();
  const [status, setStatus] = useState<AgyCliSetupStatus>();
  const [dev, setDev] = useState<AgyDevTestState>();
  const [devices, setDevices] = useState<PairedDevice[]>([]);
  const [devDevice, setDevDevice] = useState("");
  const [hostWide, setHostWide] = useState(false);
  const [deviceMissing, setDeviceMissing] = useState(false);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<
    "done" | "restored" | "failed" | "userCustom" | "keptUserModified" | "noSnapshot"
  >();
  const rootRef = useRef<HTMLDivElement>(null);
  const [saved, setSaved] = useState<AntigravityRemoteInstance>();
  const writeBusyRef = useRef(false);
  const draftTouchedRef = useRef(false);
  const visible = useCallback(() => rootRef.current !== null && !document.hidden, []);
  const canRead = useCallback(() => visible() && !writeBusyRef.current, [visible]);
  const linkWriting = useRef(false);
  const [savingLink, setSavingLink] = useState(false);
  const link = useSectionRead(
    listAntigravityInstances,
    (rows) => {
      const entry = rows.find((r) => r.officialUrl);
      setSaved(entry);
      return entry ? "ready" : "empty";
    },
    () => visible() && !linkWriting.current
  );
  async function saveLink(url: string | null) {
    if (linkWriting.current || (link.state !== "ready" && link.state !== "empty")) return;
    linkWriting.current = true;
    setSavingLink(true);
    link.invalidate();
    try {
      const target = saved
        ? { pid: saved.pid, generation: saved.generation }
        : { pid: 0, generation: 0 };
      await changeAntigravityTarget(target, url);
      linkWriting.current = false;
      link.refreshAfterWrite();
    } finally {
      linkWriting.current = false;
      setSavingLink(false);
    }
  }
  const service = useSectionRead(
    readAgyCliSetup,
    (nextStatus) => {
      if (typeof nextStatus?.statusline !== "string") throw Error("setup");
      setStatus(nextStatus);
      return "ready";
    },
    canRead
  );
  const auth = useSectionRead(
    readAgyDevTest,
    (nextDev) => {
      if (typeof nextDev?.enabled !== "boolean") throw Error("grant");
      setDev(nextDev);
      if (!draftTouchedRef.current) {
        setHostWide(nextDev.enabled && !nextDev.deviceInvalid && !!nextDev.hostWide);
        setDevDevice(nextDev.deviceId ?? "");
      }
      return "ready";
    },
    canRead
  );
  const roster = useSectionRead(
    remoteDevices,
    (list) => {
      setDevices(list.map(({ id, name, firstPairedAt }) => ({ id, name, firstPairedAt })));
      return list.length ? "ready" : "empty";
    },
    canRead
  );
  const { refresh: readService } = service;
  const { refresh: readGrant } = auth;
  const { refresh: readRoster } = roster;
  const { refresh: readLink } = link;
  const load = useCallback(() => {
    void readService();
    void readGrant();
    void readRoster();
  }, [readService, readGrant, readRoster]);
  const refreshAll = useCallback(() => {
    load();
    void readLink();
  }, [load, readLink]);
  function invalidate() {
    service.invalidate();
    auth.invalidate();
  }
  function refreshWrittenSetup() {
    writeBusyRef.current = false;
    service.refreshAfterWrite();
    auth.refreshAfterWrite();
    void readRoster();
  }

  useEffect(() => {
    const timer = setInterval(refreshAll, 10000);
    window.addEventListener("focus", refreshAll);
    document.addEventListener("visibilitychange", refreshAll);
    return () => {
      clearInterval(timer);
      window.removeEventListener("focus", refreshAll);
      document.removeEventListener("visibilitychange", refreshAll);
    };
  }, [refreshAll]);

  const enabled = takeoverChecked(status);
  const setupReady = service.state === "ready" && status !== undefined;
  const recoveryImpact = () => {
    if (
      !status?.recoveryPrompt ||
      !["contract_unknown", "contract_incompatible", "stale_restart_required"].includes(
        status.recoveryPrompt
      )
    )
      return;
    if (status.activeTurns) return "active";
    if (status.pendingActions) return "pending";
    if (status.otherConnectedClients) return "connected";
    if (
      status.activeTurns == null ||
      status.otherConnectedClients == null ||
      status.pendingActions == null
    )
      return "unknown";
  };
  const impact = recoveryImpact();

  async function toggleTakeover(on: boolean) {
    if (writeBusyRef.current || !setupReady) return;
    setBusy(true);
    writeBusyRef.current = true;
    invalidate();
    setMessage(undefined);
    try {
      if (on) {
        const result = await configureAgyCli();
        if (!result || typeof result !== "object") {
          setMessage("failed");
          writeBusyRef.current = false;
          load();
          return;
        }
        if (
          result.hookOutcome === "failed" ||
          result.statuslineOutcome === "failed" ||
          result.sharedOutcome === "stale" ||
          result.sharedOutcome === "unavailable" ||
          result.sharedOutcome === "unsupported" ||
          result.listener === "missing" ||
          result.listener === "versionMismatch" ||
          result.statuslineSnapshot === "failed"
        ) {
          setMessage("failed");
        } else if (result.statuslineOutcome === "skippedUserCustom") {
          setMessage("userCustom");
        } else {
          setMessage("done");
        }
      } else {
        const result = await restoreAgyCliConfig();
        if (
          result &&
          typeof result === "object" &&
          (result.sharedOutcome === "stale" ||
            result.sharedOutcome === "unavailable" ||
            result.hookState === "failed" ||
            result.statuslineOutcome === "failed" ||
            result.statuslineState === "failed")
        ) {
          setMessage("failed");
        } else if (
          result &&
          typeof result === "object" &&
          result.statuslineOutcome === "keptUserModified"
        ) {
          setMessage("keptUserModified");
        } else if (
          result &&
          typeof result === "object" &&
          result.statuslineOutcome === "noSnapshot"
        ) {
          setMessage("noSnapshot");
        } else {
          setMessage("restored");
        }
      }
      refreshWrittenSetup();
    } catch {
      setMessage("failed");
    } finally {
      writeBusyRef.current = false;
      setBusy(false);
    }
  }

  async function repairConfig() {
    if (writeBusyRef.current || !setupReady) return;
    setBusy(true);
    writeBusyRef.current = true;
    invalidate();
    setMessage(undefined);
    try {
      const result = await repairAgyCliConfig();
      if (
        !result ||
        typeof result !== "object" ||
        result.repaired !== true ||
        result.configIntegrity !== "complete" ||
        result.statuslineSnapshot === "failed" ||
        result.statuslineState === "failed" ||
        result.hookState === "failed"
      ) {
        setMessage(result?.statuslineState === "userCustom" ? "userCustom" : "failed");
      } else {
        setMessage("done");
      }
      refreshWrittenSetup();
    } catch {
      setMessage("failed");
    } finally {
      writeBusyRef.current = false;
      setBusy(false);
    }
  }

  const invalidDevice = dev?.deviceInvalid ? dev.deviceId : null;
  const options = antigravityDeviceOptions(devices, t, i18n.language, invalidDevice);
  const chosen = options.find((option) => option.id === devDevice && option.selectable);
  const canGrant =
    roster.state === "ready" &&
    (hostWide || (devDevice ? !!chosen : options.some((option) => option.selectable)));
  // 已有授权以服务端返回的对象为准，名单变化或失效仍可关闭。
  const showHostWide = dev?.enabled ? dev.hostWide : hostWide;
  const selectedDevice = dev?.enabled ? dev.deviceId : chosen?.id;

  async function toggleDev(on: boolean) {
    if (writeBusyRef.current || auth.state !== "ready" || (on && !canGrant)) return;
    if (on && !hostWide && !devDevice.trim()) {
      setDeviceMissing(true);
      return;
    }
    setDeviceMissing(false);
    setBusy(true);
    writeBusyRef.current = true;
    // 写操作发起即令在途旧读失效，慢读返回不得覆盖新写状态。
    invalidate();
    try {
      const deviceId = on && !hostWide ? devDevice : null;
      const next = await setAgyDevTest(on, "", deviceId, on && hostWide);
      if (next && typeof next === "object") {
        setDev(next);
        draftTouchedRef.current = false;
      }
      refreshWrittenSetup();
    } catch {
      /* 失败保留原状态 */
    } finally {
      writeBusyRef.current = false;
      setBusy(false);
    }
  }

  const state = setupState(service.state === "ready" ? status : undefined, dev?.enabled === true);
  const stateLabel = t(`antigravityRemote.state.${state}`);

  return (
    <ToolConfigCard title={t("antigravityRemote.title")} toolId="antigravity">
      <div ref={rootRef} className="space-y-3 text-sm" aria-busy={busy}>
        <InstancePanel
          saved={saved}
          state={link.state}
          onExpand={refreshAll}
          refresh={link.retry}
          writing={savingLink}
          save={saveLink}
        />
        <div className="space-y-2 border-t pt-3">
          <label className="flex items-center justify-between gap-3">
            <span className="font-medium">{t("antigravityRemote.takeover.title")}</span>
            <input
              type="checkbox"
              role="switch"
              aria-label={t("antigravityRemote.takeover.title")}
              checked={enabled}
              disabled={busy || !setupReady}
              onChange={(e) => void toggleTakeover(e.target.checked)}
            />
          </label>
          <p data-testid="agy-takeover-state" className="text-muted-foreground text-xs">
            {failed(service.state)
              ? t(`antigravityRemote.state.${service.state}`)
              : state === "needsAction"
                ? t("antigravityRemote.state.enabledOn")
                : stateLabel}
          </p>
          {failed(service.state) && (
            <Button type="button" variant="outline" size="sm" onClick={service.retry}>
              {t("antigravityRemote.takeover.recheck")}
            </Button>
          )}
          {setupReady && status?.recoveryPrompt && (
            <div className="space-y-1" data-testid="agy-service-recovery">
              <p role="status" className="text-xs">
                {t(`antigravityRemote.recovery.${status.recoveryPrompt}`)}
                {impact && <> {t(`antigravityRemote.recovery.impact.${impact}`)}</>}
                {status.officialHelpVerified && (
                  <> {t("antigravityRemote.recovery.officialHelp")}</>
                )}
              </p>
              <Button
                type="button"
                variant="outline"
                size="sm"
                data-testid="agy-service-recheck"
                disabled={busy}
                onClick={() => void readService()}
              >
                {t("antigravityRemote.recovery.recheck")}
              </Button>
            </div>
          )}
          {state === "needsAction" && (
            <p className="text-muted-foreground text-xs">
              {t("antigravityRemote.takeover.incompleteHint")}
            </p>
          )}
          {message && (
            <p role="status" className="text-muted-foreground text-xs">
              {t(`antigravityRemote.takeover.${message}`)}
            </p>
          )}
          {state === "needsAction" && (
            <Button
              type="button"
              variant="outline"
              size="sm"
              data-testid="agy-repair-config"
              disabled={busy || failed(service.state)}
              onClick={() => void repairConfig()}
            >
              {t("antigravityRemote.takeover.repair")}
            </Button>
          )}
          {enabled && setupReady && (
            <Button
              type="button"
              variant="outline"
              size="sm"
              disabled={busy}
              onClick={() => void toggleTakeover(false)}
            >
              {t("antigravityRemote.takeover.restore")}
            </Button>
          )}
        </div>
        {[auth, roster].map(
          (section, index) =>
            failed(section.state) && (
              <div key={index} role="status">
                {t(
                  index === 0
                    ? "antigravityRemote.takeover.devTitle"
                    : "antigravityRemote.takeover.devDevice"
                )}{" "}
                {t(`antigravityRemote.state.${section.state}`)}
                <Button type="button" variant="outline" size="sm" onClick={section.retry}>
                  {t("antigravityRemote.takeover.recheck")}
                </Button>
              </div>
            )
        )}
        {dev?.buildAllowed && (
          <div className="space-y-2 border-t pt-3">
            <label className="flex items-center justify-between gap-3">
              <span className="font-medium">{t("antigravityRemote.takeover.devTitle")}</span>
              <input
                type="checkbox"
                role="switch"
                aria-label={t("antigravityRemote.takeover.devTitle")}
                checked={dev.enabled}
                disabled={busy || auth.state !== "ready" || (!dev.enabled && !canGrant)}
                onChange={(e) => void toggleDev(e.target.checked)}
              />
            </label>
            <p className="text-muted-foreground text-xs">
              {t("antigravityRemote.takeover.devLimit")}
            </p>
            {dev.deviceInvalid && (
              <p role="status" data-testid="agy-dev-invalid" className="text-destructive text-xs">
                {t("antigravityRemote.takeover.deviceUnverified")}
              </p>
            )}
            {deviceMissing && (
              <p
                role="alert"
                data-testid="agy-device-required"
                className="text-destructive text-xs"
              >
                {t("antigravityRemote.takeover.deviceRequired")}
              </p>
            )}
            {options.some((option) => option.ambiguous) && (
              <p className="text-muted-foreground text-xs">
                {t("antigravityRemote.approval.rename")}
              </p>
            )}
            {options.length >= 1 && (
              <label className="flex items-center justify-between gap-3 text-xs">
                <span>{t("antigravityRemote.takeover.devDevice")}</span>
                <select
                  aria-label={t("antigravityRemote.takeover.devDevice")}
                  className="max-w-full min-w-0 rounded-md border px-1 py-0.5 text-xs"
                  value={showHostWide ? "__all__" : (selectedDevice ?? "")}
                  disabled={busy || dev.enabled || failed(roster.state)}
                  onChange={(e) => {
                    draftTouchedRef.current = true;
                    setDeviceMissing(false);
                    if (e.target.value === "__all__") {
                      setHostWide(true);
                    } else {
                      setHostWide(false);
                      setDevDevice(e.target.value);
                    }
                  }}
                >
                  <option value="">{t("antigravityRemote.takeover.selectDevice")}</option>
                  {options.map((d) => (
                    <option key={d.id} value={d.id} disabled={!d.selectable}>
                      {d.label}
                    </option>
                  ))}
                  <option value="__all__">{t("antigravityRemote.takeover.devAllDevices")}</option>
                </select>
              </label>
            )}
          </div>
        )}
        {import.meta.env.DEV && status?.supported === true && (
          <AntigravityApprovalSetup
            options={options}
            ready={!busy && setupReady && enabled && roster.state === "ready"}
          />
        )}
      </div>
    </ToolConfigCard>
  );
}
