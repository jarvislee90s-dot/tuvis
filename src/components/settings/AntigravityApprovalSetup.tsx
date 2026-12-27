import { invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";
import { Button } from "@/components/ui/button";
import type { DeviceOption } from "./antigravityDeviceOptions";
import { SETTINGS_FIELD } from "./typography";
import { failed, useSectionRead } from "./useSectionRead";

type Approval = {
  buildAllowed: boolean;
  stage: "off" | "pending" | "confirmed" | "inactive";
  revision: string | null;
  deviceId?: string;
  fileName?: string;
};

type Props = {
  options: DeviceOption[];
  ready: boolean;
};

const read = () => invoke<Approval>("read_antigravity_approval");

export function AntigravityApprovalSetup({ options, ready }: Props) {
  const { t } = useTranslation();
  const [value, setValue] = useState<Approval>();
  const [editing, setEditing] = useState(false);
  const [device, setDevice] = useState("");
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<string>();
  const writing = useRef(false);
  const { refresh, retry, state, invalidate, refreshAfterWrite } = useSectionRead(
    read,
    (next) => {
      if (typeof next?.buildAllowed !== "boolean") throw Error("approval");
      setValue(next);
      return "ready";
    },
    () => !writing.current && !document.hidden
  );
  useEffect(() => {
    void refresh();
    const timer = setInterval(refresh, 10000);
    window.addEventListener("focus", refresh);
    document.addEventListener("visibilitychange", refresh);
    return () => {
      clearInterval(timer);
      window.removeEventListener("focus", refresh);
      document.removeEventListener("visibilitychange", refresh);
    };
  }, [refresh]);

  const activeDevice = options.find(({ id }) => id === value?.deviceId);
  const canConfirm =
    ready && activeDevice?.selectable && state === "ready" && value?.stage === "pending";
  const paired = options.find((row) => row.id === device && row.selectable);
  const canEnable = ready && !!paired && state === "ready" && value?.stage === "off";
  async function change(action: "enable" | "confirm" | "clear") {
    if (
      writing.current ||
      !value ||
      (action === "enable" && !canEnable) ||
      (action === "confirm" && !canConfirm)
    )
      return;
    writing.current = true;
    setBusy(true);
    setFailure(undefined);
    invalidate();
    try {
      const next = await invoke<Approval | null>("change_antigravity_approval", {
        action,
        deviceId: action === "enable" ? device : null,
        revision: value.revision,
      });
      if (next) {
        setValue(next);
        setEditing(false);
        setDevice("");
      }
    } catch (e) {
      setFailure(
        e === "approval_hooks_conflict"
          ? "conflict"
          : e === "approval_file"
            ? "fileError"
            : e === "approval_plugins"
              ? "plugins"
              : "failed"
      );
    } finally {
      writing.current = false;
      refreshAfterWrite();
      setBusy(false);
    }
  }

  if (value?.buildAllowed === false) return null;
  if (failed(state))
    return (
      <div aria-live="polite" data-testid="agy-approval-error" className="space-x-2 text-xs">
        {t("antigravityRemote.approval.unavailable")}
        <Button size="sm" variant="outline" onClick={retry}>
          {t("antigravityRemote.approval.recheck")}
        </Button>
        {value?.revision && (
          <Button size="sm" variant="outline" disabled={busy} onClick={() => void change("clear")}>
            {t("antigravityRemote.approval.clear")}
          </Button>
        )}
      </div>
    );
  if (!value) return null;
  return (
    <div className="space-y-2 border-t pt-3 text-xs" data-testid="agy-approval" aria-busy={busy}>
      <div className="flex flex-wrap items-center justify-between gap-2">
        <span className={SETTINGS_FIELD}>{t("antigravityRemote.approval.title")}</span>
        {value.stage === "off" ? (
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={busy}
            onClick={() => setEditing(!editing)}
          >
            {editing
              ? t("antigravityRemote.approval.cancel")
              : t("antigravityRemote.approval.setup")}
          </Button>
        ) : (
          <Button
            type="button"
            variant="outline"
            size="sm"
            disabled={busy}
            onClick={() => void change("clear")}
          >
            {t("antigravityRemote.approval.clear")}
          </Button>
        )}
      </div>
      {value.stage === "off" && editing && (
        <>
          <p className="text-muted-foreground">{t("antigravityRemote.approval.limit")}</p>
          <div className="flex flex-wrap items-center justify-between gap-2">
            <select
              className="max-w-full min-w-0 rounded-md border px-1 py-1"
              aria-label={t("antigravityRemote.approval.device")}
              disabled={busy || !ready}
              value={paired?.id ?? ""}
              onChange={(e) => setDevice(e.target.value)}
            >
              <option value="">{t("antigravityRemote.takeover.selectDevice")}</option>
              {options.map((entry) => (
                <option key={entry.id} value={entry.id} disabled={!entry.selectable}>
                  {entry.label}
                </option>
              ))}
            </select>
            <Button
              type="button"
              size="sm"
              disabled={busy || !canEnable}
              onClick={() => void change("enable")}
            >
              {t("antigravityRemote.approval.enable")}
            </Button>
          </div>
          {(!ready || !options.length) && <p>{t("antigravityRemote.approval.prerequisite")}</p>}
        </>
      )}
      {(value.stage === "pending" || value.stage === "confirmed") && (
        <p className="break-all">
          {activeDevice?.label || t("antigravityRemote.approval.unnamed")} · {value.fileName}
        </p>
      )}
      {value.stage === "pending" && (
        <>
          <p className="text-muted-foreground">{t("antigravityRemote.approval.review")}</p>
          <Button
            type="button"
            size="sm"
            disabled={busy || !canConfirm}
            onClick={() => void change("confirm")}
          >
            {t("antigravityRemote.approval.confirm")}
          </Button>
        </>
      )}
      {(editing || value.stage === "pending") && options.some(({ ambiguous }) => ambiguous) && (
        <p role="alert">{t("antigravityRemote.approval.rename")}</p>
      )}
      {value.stage === "inactive" && (
        <p role="status">{t("antigravityRemote.approval.inactive")}</p>
      )}
      {failure && (
        <p role="alert" className="text-destructive">
          {t(`antigravityRemote.approval.${failure}`)}
        </p>
      )}
    </div>
  );
}
