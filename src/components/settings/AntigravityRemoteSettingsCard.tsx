import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";
import { ToolConfigCard } from "@/components/settings/ToolConfigCard";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  changeAgyShared,
  type CliWindow,
  listAgyCliWindows,
  type CliConnectionDiagnosticStatus,
  diagnoseAgyCliConnection,
  readAgyShared,
  type SharedView,
  type SharedMode,
  changeAntigravityTarget,
  listAntigravityInstances,
} from "@/lib/api/antigravity";
import type { AntigravityRemoteInstance } from "@/types/antigravity";

function key(row: AntigravityRemoteInstance) {
  return `${row.pid}:${row.generation}`;
}

function InstancePanel() {
  const { t, i18n } = useTranslation();
  const [rows, setRows] = useState<AntigravityRemoteInstance[]>([]);
  const [selected, setSelected] = useState("");
  const [draft, setDraft] = useState("");
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState<"invalid" | "stale" | "failed">();
  const row = rows.find((r) => key(r) === selected) ?? rows.find((r) => r.officialUrl) ?? rows[0];

  useEffect(() => {
    let current = true;
    void listAntigravityInstances()
      .then(
        (data) => {
          if (current) setRows(data);
        },
        () => {
          if (current) setError("failed");
        }
      )
      .finally(() => {
        if (current) setBusy(false);
      });
    return () => {
      current = false;
    };
  }, []);

  async function update(url?: string | null) {
    setBusy(true);
    setError(undefined);
    try {
      if (url !== undefined && row) await changeAntigravityTarget(row, url);
      setDraft("");
      setRows([]);
      setRows(await listAntigravityInstances());
    } catch (e) {
      setError(e === "invalid" || e === "stale" ? e : "failed");
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="space-y-3 text-sm" aria-busy={busy}>
      <p className="text-muted-foreground text-xs">{t("antigravityRemote.scope")}</p>
      <div className="flex flex-wrap items-center gap-2">
        {row && (
          <select
            className="bg-background min-w-0 rounded-md border p-1.5 text-xs"
            aria-label={t("antigravityRemote.select")}
            value={key(row)}
            disabled={busy}
            onChange={(e) => {
              setSelected(e.target.value);
              setDraft("");
              setError(undefined);
            }}
          >
            {rows.map((r) => (
              <option key={key(r)} value={key(r)}>
                PID {r.pid} · {new Date(r.generation * 1000).toLocaleString(i18n.language)}
                {!r.live ? " · " + t("antigravityRemote.inactive") : ""}
              </option>
            ))}
          </select>
        )}
        <Button type="button" variant="outline" size="sm" disabled={busy} onClick={() => update()}>
          {t("antigravityRemote.refresh")}
        </Button>
      </div>
      {!busy && !error && !rows.some((r) => r.live) && <p>{t("antigravityRemote.empty")}</p>}
      {row &&
        (row.officialUrl ? (
          <div className="space-y-1">
            <p className="text-muted-foreground text-xs">{t("antigravityRemote.saved")}</p>
            <p className="font-mono text-xs break-all">{row.officialUrl}</p>
            <Button
              type="button"
              variant="outline"
              size="sm"
              disabled={busy}
              onClick={() => update(null)}
            >
              {t("antigravityRemote.remove")}
            </Button>
          </div>
        ) : (
          <p>{t("antigravityRemote.none")}</p>
        ))}
      {row?.live && (
        <div className="space-y-2">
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
          <p className="text-muted-foreground text-xs">{t("antigravityRemote.hint")}</p>
          <Button type="button" size="sm" disabled={busy || !draft} onClick={() => update(draft)}>
            {t("antigravityRemote.save")}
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

export function AntigravityRemoteSettingsCard() {
  const { t } = useTranslation();
  return (
    <ToolConfigCard title={t("antigravityRemote.title")} toolId="antigravity">
      <InstancePanel />
      <SharedPanel />
      <CliConnectionPanel />
    </ToolConfigCard>
  );
}

function SharedPanel() {
  const { t } = useTranslation();
  const [view, setView] = useState<SharedView>();
  const [draft, setDraft] = useState<SharedMode>();
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState<"error" | "unsupported">();

  useEffect(() => {
    let current = true;
    void readAgyShared()
      .then(
        (data) => {
          if (current) setView(data);
        },
        () => {
          if (current) setError("error");
        }
      )
      .finally(() => {
        if (current) setBusy(false);
      });
    return () => {
      current = false;
    };
  }, []);

  async function update(mode?: SharedMode | "restore") {
    setBusy(true);
    setError(undefined);
    try {
      setView(mode && view ? await changeAgyShared(view.revision, mode) : await readAgyShared());
      setDraft(undefined);
    } catch (e) {
      setError(e === "unsupported" ? "unsupported" : "error");
      if (e !== "unsupported") setView(undefined);
    } finally {
      setBusy(false);
    }
  }

  return (
    <fieldset className="mt-4 space-y-2 border-t pt-3 text-xs" disabled={busy}>
      <legend className="font-medium">{t("agyShared.title")}</legend>
      <p className="text-muted-foreground">{t("agyShared.hint")}</p>
      {view && (
        <>
          <p>
            {t("agyShared.current")} {t(`agyShared.${view.mode}`)}
          </p>
          {(["off", "attach", "auto-start"] as const).map((mode) => (
            <label key={mode} className="flex items-center gap-2">
              <input
                type="radio"
                name="agyShared"
                checked={(draft ?? view.mode) === mode}
                disabled={!view.supported}
                onChange={() => setDraft(mode)}
              />
              {t(`agyShared.${mode}`)}
            </label>
          ))}
          {!view.supported && <p>{t("agyShared.readOnly")}</p>}
        </>
      )}
      <div className="flex flex-wrap gap-2">
        <Button
          type="button"
          size="sm"
          disabled={!view?.supported || !draft || draft === view.mode}
          onClick={() => update(draft)}
        >
          {t("agyShared.save")}
        </Button>
        {view?.supported && view.owned && (
          <Button type="button" variant="outline" size="sm" onClick={() => update("restore")}>
            {t("agyShared.restore")}
          </Button>
        )}
        <Button type="button" variant="outline" size="sm" onClick={() => update()}>
          {t("agyShared.refresh")}
        </Button>
      </div>
      {error && (
        <p className="text-destructive" role="alert">
          {t(`agyShared.${error}`)}
        </p>
      )}
    </fieldset>
  );
}

function CliConnectionPanel() {
  const { t } = useTranslation();
  const [rows, setRows] = useState<CliWindow[]>();
  const [selected, setSelected] = useState("");
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<
    CliConnectionDiagnosticStatus | "unavailable" | "listUnavailable"
  >();
  const windowVerified =
    result === "shared" || result === "peer_busy" || result === "peer_unverified";
  const hasObservation = result && result !== "unavailable" && result !== "listUnavailable";

  async function refresh(check: boolean) {
    setBusy(true);
    setResult(undefined);
    try {
      if (check) {
        const status = await diagnoseAgyCliConnection(selected);
        setResult(status ?? "unavailable");
      } else {
        setSelected("");
        setRows(undefined);
        setRows(await listAgyCliWindows());
      }
    } catch {
      setResult(check ? "unavailable" : "listUnavailable");
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="space-y-2 border-t pt-3 text-xs" aria-busy={busy}>
      <div className="flex flex-wrap items-center gap-2">
        <Button variant="outline" size="sm" disabled={busy} onClick={() => refresh(false)}>
          {t("antigravityRemote.windows")}
        </Button>
        {rows && rows.length > 0 && (
          <>
            <select
              className="bg-background max-w-full min-w-0 rounded-md border p-1.5"
              aria-label={t("antigravityRemote.window")}
              disabled={busy}
              value={selected}
              onChange={(event) => {
                setSelected(event.target.value);
                setResult(undefined);
              }}
            >
              <option value="">{t("antigravityRemote.window")}</option>
              {rows.map(({ sessionId, pid, project }, index) => (
                <option key={sessionId} value={sessionId}>
                  #{index + 1} · PID {pid} · {project || t("antigravityRemote.window")}
                </option>
              ))}
            </select>
            <Button
              variant="outline"
              size="sm"
              disabled={busy || !selected}
              onClick={() => refresh(true)}
            >
              {t("antigravityRemote.check")}
            </Button>
          </>
        )}
      </div>
      <div aria-live="polite" className="space-y-1">
        {busy ? (
          <p>{t("antigravityRemote.checking")}</p>
        ) : (
          <>
            {selected && <p>{t("antigravityRemote.diagnostic.listed")}</p>}
            {hasObservation && (
              <p>
                {t(
                  windowVerified
                    ? "antigravityRemote.diagnostic.windowVerified"
                    : "antigravityRemote.diagnostic.windowNotVerified"
                )}
              </p>
            )}
            {result && <p>{t(`antigravityRemote.diagnostic.${result}`)}</p>}
            {!result && rows?.length === 0 && <p>{t("antigravityRemote.noWindows")}</p>}
          </>
        )}
        {selected && (
          <div className="text-muted-foreground">
            <p>{t("antigravityRemote.diagnostic.readNotChecked")}</p>
            <p>{t("antigravityRemote.diagnostic.sendDisabled")}</p>
          </div>
        )}
      </div>
      <p className="text-muted-foreground">{t("antigravityRemote.cliHint")}</p>
    </div>
  );
}
