import i18n from "@/i18n";
import { useEffect, useRef } from "react";
import type { useWindowsCodexStop } from "./useWindowsCodexStop";

type Props = { control: ReturnType<typeof useWindowsCodexStop>; readOnly?: boolean };
const prefix = "mobile.codex.windowsStop.";
const actionClass =
  "min-h-11 rounded-lg border border-[var(--bd)] px-3 py-1 text-xs font-medium disabled:opacity-40";
const panelClass =
  "min-w-0 space-y-1.5 rounded-lg border border-amber-500/40 bg-amber-500/5 p-2 text-xs text-[var(--tx)]";

// The ledger's phase_reason values (including "unverified"/"uncertain")
// describe ordinary durable states, not an operation failure. The card's
// main status already conveys them, so do not repeat or contradict it.
function isLedgerPhaseReason(reasonCode: string): boolean {
  switch (reasonCode) {
    case "stop_claimed_unverified":
    case "stop_accepted_unverified":
    case "stop_dispatch_uncertain":
    case "stop_interrupt_verified":
    case "stop_terminal_only":
    case "stop_queue_resumed":
      return true;
    default:
      return false;
  }
}

// Never translate a server-supplied code into an arbitrary locale key.
export function windowsStopReasonText(reasonCode?: string | null): string {
  switch (reasonCode) {
    case "stop_previous_target_retired":
      return i18n.t(prefix + "previousTargetRetired");
    case "stop_local_guard_unavailable":
      return i18n.t(prefix + "localGuardUnavailable");
    case "stop_windows_profile_unverified":
    case "profile_unverified":
      return i18n.t(prefix + "profileUnverified");
    case "stop_attempt_exists":
    case "stop_target_token_consumed":
      return i18n.t(prefix + "attemptExists");
    case "stop_device_unapproved":
    case "stop_writes_disabled":
    case "remote_writes_disabled":
      return i18n.t(prefix + "deviceUnapproved");
    case "stop_host_unverified":
    case "stop_target_unverified":
    case "stop_formal_target_unverified":
    case "operation_target_stale":
    case "operation_runtime_unknown":
      return i18n.t(prefix + "targetUnverified");
    case "stop_target_token_invalid":
    case "stop_target_token_required":
    case "stop_attempt_stale":
      return i18n.t(prefix + "expired");
    case "no_active_turn":
    case "operation_no_active_turn":
      return i18n.t(prefix + "noActiveTurn");
    case "operation_auto_adapt_off":
      return i18n.t(prefix + "adaptOff");
    case "operation_blocking_pending":
      return i18n.t(prefix + "pending");
    case "operation_queue_paused":
      return i18n.t(prefix + "queueProtected");
    case "stop_resume_not_verified":
    case "stop_not_eligible":
      return i18n.t(prefix + "resumeNotVerified");
    case "stop_dispatch_unconfirmed":
      return i18n.t(prefix + "latestActionUnknown");
    case "stop_state_busy":
    case "stop_claim_unavailable":
      return i18n.t(prefix + "stateBusy");
    default:
      return i18n.t(prefix + "unavailable");
  }
}

export function WindowsCodexStopConfirmation({ control, readOnly }: Props) {
  const target = control.confirmation;
  const panelRef = useRef<HTMLDivElement>(null);
  const cancelRef = useRef<HTMLButtonElement>(null);
  const token = target?.token;
  // Focus the nondestructive choice and bring the shared confirmation into
  // view, once per frozen ticket, even when opened from a distant entry.
  useEffect(() => {
    if (!token) return;
    const former = document.activeElement;
    const panel = panelRef.current;
    cancelRef.current?.focus({ preventScroll: true });
    panel?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
    return () => {
      if (
        former instanceof HTMLElement &&
        former.isConnected &&
        (document.activeElement === document.body || panel?.contains(document.activeElement))
      ) {
        former.focus({ preventScroll: true });
      }
    };
  }, [token]);
  if (!target) return null;
  return (
    <div
      role="alertdialog"
      ref={panelRef}
      onKeyDown={(event) => {
        if (event.key === "Escape") {
          event.preventDefault();
          event.stopPropagation();
          control.cancelStopConfirmation();
        }
      }}
      aria-label={i18n.t(prefix + "confirmTitle")}
      data-testid="windows-stop-confirmation"
      className={panelClass}
    >
      <p className="font-semibold">{i18n.t(prefix + "confirmTitle")}</p>
      <p className="break-all">{i18n.t(prefix + "turn", { turnId: target.turnId })}</p>
      <p>{i18n.t(prefix + "confirmRisk")}</p>
      <p>{i18n.t(prefix + (target.channel === "desktop_ipc" ? "ipc" : "narrow"))}</p>
      <div className="flex flex-wrap gap-2">
        <button
          type="button"
          className={actionClass + " bg-amber-600 text-white"}
          data-testid="windows-stop-confirm"
          disabled={readOnly || control.stopping || !control.canStop}
          onClick={() => void control.confirmStop()}
        >
          {i18n.t(prefix + "confirm")}
        </button>
        <button
          type="button"
          className={actionClass}
          data-testid="windows-stop-cancel"
          ref={cancelRef}
          onClick={() => control.cancelStopConfirmation()}
        >
          {i18n.t(prefix + "cancel")}
        </button>
      </div>
    </div>
  );
}

export function WindowsCodexStopStatus({ control }: Props) {
  if (control.attempt || control.confirmation || control.result === "uncertain") return null;
  if (control.canStop && !control.stopping && control.result !== "not_sent") {
    return control.previousStopTurnId ? (
      <p data-testid="windows-stop-previous-turn" className="text-xs break-words text-[var(--mut)]">
        {i18n.t(prefix + "previousTurn", { turnId: control.previousStopTurnId })}
      </p>
    ) : null;
  }
  return (
    <div
      data-testid="windows-stop-status"
      className="flex flex-wrap items-center gap-2 text-xs text-[var(--mut)]"
    >
      <span className="min-w-0 flex-1">
        {control.stopping
          ? i18n.t(prefix + "stopping")
          : control.result === "not_sent"
            ? i18n.t(prefix + "notSent")
            : windowsStopReasonText(control.reasonCode)}
      </span>
      {!control.stopping && (
        <button
          type="button"
          className={actionClass}
          data-testid="windows-stop-refresh"
          onClick={() => void control.refresh()}
        >
          {i18n.t(prefix + "refresh")}
        </button>
      )}
    </div>
  );
}

export function WindowsCodexStopAttemptCard({ control, readOnly }: Props) {
  const a = control.attempt;
  if (!a && control.result !== "uncertain") return null;
  const verified = a?.phase === "interrupted" || a?.phase === "terminal_verified";
  const resumed = a?.phase === "resumed";
  // A missing or unreadable GET is not a current receipt for another
  // device's attempt. Distinguish historical facts from a live actionable
  // attempt; a previously verified resumed receipt remains historical truth.
  const stale = !!a && !resumed && !control.attemptFresh;
  const phase = a?.phase;
  const phaseKey =
    phase === "accepted" ||
    phase === "interrupted" ||
    phase === "terminal_verified" ||
    phase === "resumed"
      ? phase
      : "uncertain";
  // A conservative true from the HTTP deadline is not a fresh pause observation.
  const paused = control.queuePauseKnown === false ? undefined : control.queuePaused;
  return (
    <div
      data-testid="windows-stop-attempt"
      data-phase={phaseKey}
      data-fresh={!stale}
      className={panelClass}
      role="status"
    >
      {stale && <p className="font-semibold">{i18n.t(prefix + "staleAttempt")}</p>}
      <p className={stale ? "text-[var(--mut)]" : "font-semibold"}>{i18n.t(prefix + phaseKey)}</p>
      {a && <p className="break-all">{i18n.t(prefix + "turn", { turnId: a.turnId })}</p>}
      <p>
        {i18n.t(
          prefix +
            (paused === true
              ? stale
                ? "latestQueuePaused"
                : "paused"
              : paused === false
                ? "notPaused"
                : "pauseUnknown")
        )}
      </p>
      {!resumed && !stale && (
        <p>
          {i18n.t(
            prefix +
              (verified && control.reasonCode === "stop_local_guard_unavailable"
                ? "heldGuardNext"
                : verified && control.result !== "uncertain"
                  ? "verifiedNext"
                  : "unknownNext")
          )}
        </p>
      )}
      {a && control.resumeNotApplied && (
        <p data-testid="windows-stop-resume-not-applied">{i18n.t(prefix + "resumeNotApplied")}</p>
      )}
      {a && control.result === "uncertain" && (
        <p>{i18n.t(prefix + (verified ? "resumeOutcomeUnknown" : "latestActionUnknown"))}</p>
      )}
      {a &&
        !stale &&
        control.reasonCode &&
        control.reasonCode !== "stop_attempt_exists" &&
        control.reasonCode !== "stop_resume_not_applied" &&
        !isLedgerPhaseReason(control.reasonCode) &&
        !(control.reasonCode === "stop_dispatch_unconfirmed" && control.result === "uncertain") && (
          <p>{windowsStopReasonText(control.reasonCode)}</p>
        )}
      {a && !stale && !a.dispatchDone && <p>{i18n.t(prefix + "workerPending")}</p>}
      <div className="flex flex-wrap gap-2">
        <button
          type="button"
          className={actionClass}
          data-testid="windows-stop-attempt-refresh"
          disabled={control.attemptBusy || control.stopping}
          onClick={() => void control.refresh()}
        >
          {i18n.t(prefix + "refresh")}
        </button>
        {!resumed && !stale && a?.canReconcile && (
          <button
            type="button"
            className={actionClass}
            data-testid="windows-stop-reconcile"
            disabled={readOnly || control.attemptBusy || control.stopping}
            onClick={() => void control.reconcile()}
          >
            {i18n.t(prefix + "reconcile")}
          </button>
        )}
        {verified && !stale && a.dispatchDone && a.canResume && control.result !== "uncertain" && (
          <button
            type="button"
            className={actionClass + " font-semibold"}
            data-testid="windows-stop-resume"
            disabled={readOnly || control.attemptBusy || control.stopping}
            onClick={() => void control.resume()}
          >
            {i18n.t(prefix + "resume")}
          </button>
        )}
      </div>
    </div>
  );
}
