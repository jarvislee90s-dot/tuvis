import { useLayoutEffect, useRef, useState } from "react";
import i18n from "@/i18n";
import { newActionId } from "../codexIpcApi";
import { currentPairingEpoch } from "../pairing-epoch";
import { stopEnabled, ownsReceipt, revoked, sendAgy, type ControlView } from "./api";
import { readPendingSlot, writePendingSlot } from "./pendingDrafts";

export function stopKey(epoch: number, v: ControlView) {
  return JSON.stringify([epoch, v.hostId, v.sessionId, v.viewId, v.turn, "stop"]);
}
export function StopTurn({
  blocked,
  view,
  epoch,
  refresh,
  expire,
  button,
}: {
  blocked: () => boolean;
  view: ControlView;
  epoch: number;
  refresh: () => void;
  expire: () => void;
  button: string;
}) {
  const [confirm, setConfirm] = useState(false);
  const [state, setState] = useState<string>();
  const lock = useRef<{ controller: AbortController; id: string } | null>(null);
  const key = stopKey(epoch, view);
  useLayoutEffect(
    () => () => {
      const own = lock.current;
      if (!own) return;
      lock.current = null;
      own.controller.abort();
      if (
        epoch === currentPairingEpoch() &&
        readPendingSlot(key)?.actionId === own.id &&
        readPendingSlot(key)?.state === "checking"
      ) {
        writePendingSlot(key, { state: "unknown" });
      }
    },
    [key, epoch]
  );
  async function submit() {
    if (!stopEnabled(view)) {
      setConfirm(false);
      refresh();
      return;
    }
    if (
      blocked() ||
      lock.current ||
      readPendingSlot(key)?.actionId ||
      currentPairingEpoch() !== epoch ||
      !view.binding ||
      !view.turn
    )
      return;
    const req = {
      expectedHostId: view.hostId,
      sessionId: view.sessionId,
      binding: view.binding,
      turn: view.turn,
      kind: "stop" as const,
      actionId: newActionId(),
    };
    const controller = new AbortController();
    lock.current = { controller, id: req.actionId };
    const current = () =>
      !controller.signal.aborted &&
      lock.current?.controller === controller &&
      epoch === currentPairingEpoch() &&
      readPendingSlot(key)?.actionId === req.actionId;
    writePendingSlot(key, { kind: "stop", actionId: req.actionId, state: "checking" });
    setState("checking");
    const timeout = setTimeout(() => {
      if (!current()) return;
      controller.abort();
      writePendingSlot(key, { state: "unknown" });
      setState("unknown");
      refresh();
    }, 15000);
    controller.signal.addEventListener("abort", () => clearTimeout(timeout), { once: true });
    let result: "unknown" | "applied" | "notSent" | "accepted" = "unknown";
    try {
      const r = await sendAgy(req, controller.signal);
      if (
        ownsReceipt(req, r, epoch, currentPairingEpoch()) &&
        (r.state === "applied" || r.state === "notSent" || r.state === "accepted")
      )
        result = r.state;
    } catch (e) {
      if (current() && revoked(e)) {
        expire();
        return;
      }
    } finally {
      clearTimeout(timeout);
    }
    if (!current()) return;
    writePendingSlot(key, {
      state: result,
      actionId: result === "applied" || result === "notSent" ? undefined : req.actionId,
    });
    setState(result);
    refresh();
  }
  if (state && state !== "checking") return null;
  if (state)
    return <span role="status">{i18n.t("mobile.antigravity.pendingCard.state." + state)}</span>;
  return (
    <div className="flex flex-wrap gap-2">
      <button
        type="button"
        key={confirm ? "confirm" : "stop"}
        className={button}
        onKeyDown={(e) => {
          if (e.repeat && (e.key === "Enter" || e.key === " ")) e.preventDefault();
        }}
        onClick={(e) => {
          if (e.detail > 1) return;
          if (confirm) void submit();
          else setConfirm(true);
        }}
      >
        {i18n.t(confirm ? "mobile.antigravity.confirmStop" : "mobile.antigravity.pendingCard.stop")}
      </button>
      {confirm && (
        <button type="button" className={button} onClick={() => setConfirm(false)}>
          {i18n.t("mobile.antigravity.cancelStop")}
        </button>
      )}
    </div>
  );
}
