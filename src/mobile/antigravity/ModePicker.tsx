import { useEffect, useRef, useState } from "react";
import { modeScopeKey, readPendingSlot, writePendingSlot } from "./pendingDrafts";
import i18n from "../../i18n";
import { newActionId } from "../codexIpcApi";
import { currentPairingEpoch } from "../pairing-epoch";
import {
  getAgyReceipt,
  ownsReceipt,
  modeEnabled,
  revoked,
  sendAgy,
  type ControlView,
  type Receipt,
} from "./api";

type Props = {
  view: ControlView;
  renewing?: boolean;
  epoch: number;
  expire: () => void;
  refresh: () => void;
};

// 仅 CLI 形态展示模式观察/切换。App 形态严禁渲染。
export function ModePicker({ view, epoch, expire, refresh, renewing = false }: Props) {
  const [selected, setSelected] = useState<string>(view.currentMode ?? "");
  const key = modeScopeKey(epoch, view);
  const { state, actionId: pendingActionId } = readPendingSlot(key) ?? {};
  const [, redraw] = useState(0);
  function update(state: Receipt["state"], actionId?: string) {
    if (epoch !== currentPairingEpoch()) return;
    writePendingSlot(key, { state, actionId, kind: "mode" });
    redraw((v) => v + 1);
  }
  const [busy, setBusy] = useState(false);
  const inflight = useRef<AbortController | null>(null);

  useEffect(() => {
    inflight.current?.abort();
    inflight.current = null;
    setBusy(false);
    setSelected(view.currentMode ?? "");
  }, [key, view.currentMode]);

  useEffect(() => {
    setBusy(false);
    return () => {
      inflight.current?.abort();
      inflight.current = null;
    };
  }, [view.binding, renewing]);

  if (view.form !== "cli") return null;

  const hasCurrent = typeof view.currentMode === "string" && view.currentMode.trim().length > 0;
  const options = Array.isArray(view.modes) ? view.modes : [];
  const canSwitch = modeEnabled(view);

  if (!hasCurrent && !canSwitch) return null;

  function applyReceipt(actionId: string, receipt: Receipt) {
    if (
      !ownsReceipt(
        { expectedHostId: view.hostId, sessionId: view.sessionId, actionId },
        receipt,
        epoch,
        currentPairingEpoch()
      )
    ) {
      update("unknown", actionId);
      return;
    }
    const terminal = receipt.state === "applied" || receipt.state === "notSent";
    update(receipt.state, terminal ? undefined : actionId);
    if (receipt.state === "applied") refresh();
  }

  async function submitMode() {
    if (
      epoch !== currentPairingEpoch() ||
      renewing ||
      !canSwitch ||
      !options.includes(selected) ||
      busy ||
      pendingActionId ||
      !selected ||
      selected === view.currentMode
    )
      return;
    const actionId = newActionId();
    const controller = new AbortController();
    inflight.current = controller;
    setBusy(true);
    update("checking", actionId);
    try {
      const receipt = await sendAgy(
        {
          expectedHostId: view.hostId,
          sessionId: view.sessionId,
          binding: view.binding!,
          actionId,
          kind: "mode",
          revision: view.modeRevision!,
          value: selected,
        },
        controller.signal
      );
      if (controller.signal.aborted || epoch !== currentPairingEpoch()) return;
      applyReceipt(actionId, receipt);
    } catch (error) {
      if (controller.signal.aborted || epoch !== currentPairingEpoch()) return;
      update("unknown", actionId);
      if (revoked(error)) expire();
    } finally {
      if (inflight.current === controller) {
        inflight.current = null;
        setBusy(false);
      }
    }
  }

  async function checkMode() {
    if (epoch !== currentPairingEpoch() || busy || !pendingActionId) return;
    const actionId = pendingActionId;
    const controller = new AbortController();
    inflight.current = controller;
    setBusy(true);
    try {
      const receipt = await getAgyReceipt(view.hostId, view.sessionId, actionId, controller.signal);
      if (controller.signal.aborted || epoch !== currentPairingEpoch()) return;
      applyReceipt(actionId, receipt);
    } catch (error) {
      if (controller.signal.aborted || epoch !== currentPairingEpoch()) return;
      update("unknown", actionId);
      if (revoked(error)) expire();
    } finally {
      if (inflight.current === controller) {
        inflight.current = null;
        setBusy(false);
      }
    }
  }

  if (!canSwitch) {
    return (
      <div className="mx-4 mt-2 inline-flex items-center gap-1.5 rounded-lg border border-[var(--stroke-subtle)] px-2.5 py-1 text-xs text-[var(--mut)]">
        <span>{i18n.t("mobile.antigravity.mode.label")}:</span>
        <span className="font-medium text-[var(--tx)]">{view.currentMode}</span>
      </div>
    );
  }

  return (
    <div className="mx-4 mt-2 flex flex-wrap items-center gap-2 rounded-xl border border-[var(--stroke-subtle)] px-3 py-2 text-xs">
      <label className="text-[var(--mut)]" htmlFor={`agy-mode-${view.sessionId}`}>
        {i18n.t("mobile.antigravity.mode.label")}
      </label>
      <select
        id={`agy-mode-${view.sessionId}`}
        value={selected}
        disabled={busy || !!pendingActionId}
        onChange={(e) => setSelected(e.target.value)}
        className="min-h-9 rounded-lg border border-[var(--stroke-subtle)] bg-[var(--surface-conversation)] px-2 text-xs"
      >
        {!options.includes(view.currentMode!) && (
          <option disabled value={view.currentMode}>
            {view.currentMode}
          </option>
        )}
        {options.map((m) => (
          <option key={m} value={m}>
            {m}
          </option>
        ))}
      </select>
      <button
        type="button"
        disabled={
          renewing ||
          busy ||
          !!pendingActionId ||
          !options.includes(selected) ||
          !selected ||
          selected === view.currentMode
        }
        onClick={() => void submitMode()}
        className="min-h-9 rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] px-3 text-xs font-medium text-[var(--accent-label)] disabled:opacity-50"
      >
        {i18n.t("mobile.antigravity.mode.switch")}
      </button>
      {state && (
        <span role="status" className="text-[var(--mut)]">
          {i18n.t(`mobile.antigravity.pendingCard.state.${state}`)}
        </span>
      )}
      {pendingActionId && !busy && (
        <button
          type="button"
          disabled={busy}
          onClick={() => void checkMode()}
          className="min-h-9 rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] px-2.5 text-xs"
        >
          {i18n.t("mobile.antigravity.pendingCard.checkResult")}
        </button>
      )}
    </div>
  );
}
