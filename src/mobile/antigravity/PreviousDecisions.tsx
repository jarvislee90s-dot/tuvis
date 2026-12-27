import { subscribeMarkers, limitedStorage } from "./markers";
import { stopKey } from "./StopTurn";
import {
  checkNamespace,
  subscribeTurnActions,
  lastStopResult,
  reconcileSteer,
  latestSteer,
  readPendingSlot,
} from "./pendingDrafts";
import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import i18n from "../../i18n";
import { currentPairingEpoch } from "../pairing-epoch";
import {
  getAgyReceipt,
  modeEnabled,
  ownsReceipt,
  revoked,
  type ControlView,
  type Receipt,
} from "./api";
import {
  modeScopeKey,
  pendingScopeKey,
  previousActions,
  retireDrafts,
  writePendingSlot,
} from "./pendingDrafts";

export function PreviousDecisions({
  view,
  epoch,
  expire,
  refresh,
}: {
  view: ControlView;
  epoch: number;
  expire: () => void;
  refresh?: () => void;
}) {
  const { hostId, sessionId, pending } = view;
  const physical = view.viewId ?? view.outbox?.viewId ?? "";
  const namespace = checkNamespace(hostId, sessionId, physical);
  const limited = useSyncExternalStore(
    subscribeMarkers,
    () =>
      limitedStorage(hostId, sessionId, view.form, physical, namespace) ||
      (view.form === "cli" &&
        !!view.checkScope &&
        limitedStorage(
          hostId,
          sessionId,
          view.form,
          physical,
          checkNamespace(hostId, sessionId, "pretool-" + view.checkScope)
        ))
  );
  const visible = new Set<string>();
  if (pending) visible.add(pendingScopeKey(epoch, view, pending));
  if (modeEnabled(view)) visible.add(modeScopeKey(epoch, view));
  const currentStop = stopKey(epoch, view);
  const last =
    useSyncExternalStore(subscribeTurnActions, () =>
      readPendingSlot(currentStop)?.actionId ? readPendingSlot(currentStop) : undefined
    ) ?? readPendingSlot(currentStop);
  const history = lastStopResult(epoch, hostId, sessionId);
  if (last && (!last.actionId || last.state === "checking")) visible.add(currentStop);
  const jump = latestSteer(epoch, hostId, sessionId);
  if (jump && !jump.slot.actionId) visible.add(jump.key);
  const actions = previousActions(epoch, hostId, sessionId, visible);
  useEffect(() => {
    retireDrafts(epoch, hostId, sessionId, visible);
  });
  if (!limited && !actions.length && !history && !last?.state && !jump?.slot.message) return null;
  return (
    <section
      aria-label={i18n.t("mobile.antigravity.pendingCard.previousAction")}
      className="max-h-[18dvh] shrink-0 overflow-y-auto"
    >
      {limited && <p role="alert">{i18n.t("mobile.antigravity.pendingCard.storageLimited")}</p>}
      {jump?.slot.message && !jump.slot.actionId && (
        <div role="status" className="mx-4 my-1 text-xs">
          {i18n.t("mobile.antigravity.outbox.jump")} · <bdi>{jump.slot.resultId?.slice(-8)}</bdi> ·{" "}
          {i18n.t("mobile.antigravity.outbox." + jump.slot.message)}
        </div>
      )}
      {history && history.key !== currentStop && (
        <div role="status" className="mx-4 my-1 text-xs">
          {i18n.t("mobile.antigravity.pendingCard.stop")} · <bdi>{history.actionId.slice(-8)}</bdi>{" "}
          · {i18n.t("mobile.antigravity.pendingCard.state." + history.state)}
        </div>
      )}
      {last?.state && !last.actionId && (
        <span role="status" className="mx-4 text-xs">
          {i18n.t("mobile.antigravity.pendingCard.stop")} ·{" "}
          {i18n.t("mobile.antigravity.pendingCard.state." + last.state)}
        </span>
      )}
      {actions.map(({ key, actionId, kind }) => (
        <Previous
          key={actionId}
          slot={key}
          kind={kind}
          actionId={actionId}
          epoch={epoch}
          host={hostId}
          session={sessionId}
          expire={expire}
          refresh={refresh}
        />
      ))}
    </section>
  );
}

function Previous({
  kind,
  slot,
  actionId,
  host,
  session,
  epoch,
  expire,
  refresh,
}: {
  kind?: string;
  slot: string;
  actionId: string;
  host: string;
  session: string;
  epoch: number;
  expire: () => void;
  refresh?: () => void;
}) {
  const [jump, setJump] = useState(() => readPendingSlot(slot)?.message);
  const request = useRef<AbortController | null>(null);
  const preTool =
    (kind === "approve" || kind === "reject") && /^pretool-[a-f0-9]{64}$/.test(JSON.parse(slot)[3]);
  const [state, setState] = useState<Receipt["state"]>(
    preTool && readPendingSlot(slot)?.state === "accepted" ? "accepted" : "unknown"
  );
  useEffect(() => () => request.current?.abort(), []);
  async function check() {
    if (request.current || epoch !== currentPairingEpoch()) return;
    const controller = new AbortController();
    request.current = controller;
    setState("checking");
    try {
      const receipt = await getAgyReceipt(host, session, actionId, controller.signal);
      if (controller.signal.aborted || epoch !== currentPairingEpoch()) return;
      if (
        !ownsReceipt(
          { expectedHostId: host, sessionId: session, actionId },
          receipt,
          epoch,
          currentPairingEpoch()
        )
      ) {
        setState("unknown");
        return;
      }
      if (kind === "steer") {
        setJump(reconcileSteer(slot, receipt));
        const current = readPendingSlot(slot);
        setState(current?.state ?? "unknown");
        if (current && !current.actionId) refresh?.();
        return;
      }
      if (preTool && !["accepted", "unknown", "checking", "notSent"].includes(receipt.state)) {
        setState("unknown");
        return;
      }
      if (
        kind === "stop" &&
        !["applied", "notSent", "unknown", "accepted", "checking"].includes(receipt.state)
      ) {
        setState("unknown");
        return;
      }
      if (receipt.state === "applied" || receipt.state === "notSent")
        writePendingSlot(slot, { actionId: undefined, state: receipt.state });
      if (kind === "stop" && (receipt.state === "applied" || receipt.state === "notSent"))
        refresh?.();
      setState(receipt.state === "checking" ? "unknown" : receipt.state);
    } catch (error) {
      if (controller.signal.aborted || epoch !== currentPairingEpoch()) return;
      setState("unknown");
      if (revoked(error)) expire();
    } finally {
      request.current = null;
    }
  }
  const label: Record<string, string> = {
    stop: "stop",
    approve: "allowOnce",
    reject: "reject",
    answer: "submitAnswers",
    returnPlan: "returnPlan",
    acceptPlan: "approvePlan",
  };
  const operation =
    kind === "steer"
      ? i18n.t("mobile.antigravity.outbox.jump")
      : kind === "mode"
        ? i18n.t("mobile.antigravity.mode.switch")
        : i18n.t("mobile.antigravity.pendingCard." + (label[kind ?? ""] ?? "previousAction"));
  return (
    <div className="mx-4 my-1 text-xs">
      {operation} · <bdi>{actionId.slice(-8)}</bdi> ·{" "}
      {jump
        ? i18n.t("mobile.antigravity.outbox." + jump)
        : preTool && state === "accepted"
          ? i18n.t("mobile.antigravity.pendingCard.forwarded")
          : preTool && state === "notSent"
            ? i18n.t("mobile.antigravity.pendingCard.notForwarded")
            : i18n.t("mobile.antigravity.pendingCard.state." + state)}{" "}
      {state !== "applied" && state !== "notSent" && (
        <button
          className="min-h-10 px-2"
          disabled={state === "checking"}
          onClick={() => void check()}
        >
          {i18n.t("mobile.antigravity.pendingCard.checkResult")}
        </button>
      )}
    </div>
  );
}
