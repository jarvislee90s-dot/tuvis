import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import {
  fetchCodexStopEscape,
  interruptWindowsCodexTurn,
  reconcileWindowsStopAttempt,
  resumeWindowsStopAttempt,
  type InterruptTurnResult,
  type StopTarget,
  type StopAttempt,
  type StopEscapeInfo,
} from "./codexIpcApi";
import { currentConfirmedHostId, currentIdentityRevision, subscribeIdentityRevision } from "./api";
import { currentPairingEpoch, subscribePairingEpoch } from "./pairing-epoch";
import { beginWindowsStopObservation } from "./windowsStopObservation";

export interface WindowsCodexStopControl {
  info?: StopEscapeInfo;
  attempt?: StopAttempt;
  attemptFresh: boolean;
  previousStopTurnId?: string;
  queuePaused?: boolean;
  queuePauseKnown: boolean;
  queueFactsKey?: string;
  resumeNotApplied?: boolean;
  canStop: boolean;
  confirmation: StopTarget | null;
  openStopConfirmation: () => void;
  cancelStopConfirmation: () => void;
  confirmStop: () => Promise<void>;
  stopping: boolean;
  result: "not_sent" | "uncertain" | null;
  refresh: () => Promise<void>;
  observeCallerStop: (order: number, info: StopEscapeInfo, attempt?: StopAttempt) => void;
  reconcile: () => Promise<void>;
  resume: () => Promise<void>;
  attemptBusy: boolean;
  reasonCode?: string;
}

const POLL_MS = 2500;
const TICKET_MS = 15000;
const FRONT_MS = 30000;
const READ_DEADLINE_MS = 10000;

type StopEvidence = Pick<
  StopTarget,
  "hostId" | "sessionId" | "turnId" | "channel" | "generationDigest"
>;
type StopReadEvidence = StopEvidence & {
  readReference: string;
  claimed?: { attemptId: string; revision: number };
};
type StopResumeReference = Pick<
  StopAttempt,
  "hostId" | "sessionId" | "turnId" | "attemptId" | "revision"
>;

interface Unknown {
  turnId: string;
  stop?: StopReadEvidence;
  resume?: { attemptId: string; revision: number };
  frontUntilMs: number;
  frontDone: boolean;
  knownNotSent?: true;
}
interface Unresolved {
  unknown?: Unknown;
  attempt?: StopAttempt;
  previousStopTurnId?: string;
  retiredTurns?: string[];
}
// In-memory observation cache is separated by pairing epoch. The only
// cross-reload marker is a sessionStorage record of an unresolved action.
// It contains a non-authorizing read reference, never the Stop write token.
const unresolvedByScope = new Map<string, Unresolved>();
let rememberedEpoch = -1;
const STORAGE_PREFIX = "tuvis:windows-stop-pending-v1:";

function validReadReference(value: unknown): value is string {
  return typeof value === "string" && /^[0-9a-f]{64}$/.test(value);
}

function readGuardBytes(key: string | undefined): string | null | undefined {
  try {
    return key ? sessionStorage.getItem(key) : undefined;
  } catch {
    return undefined;
  }
}

function loadUnknown(key: string | undefined, hostId: string, sessionId: string) {
  return parseGuard(readGuardBytes(key), hostId, sessionId);
}

function parseGuard(raw: string | null | undefined, hostId: string, sessionId: string) {
  if (raw === undefined) return { storageOkay: false };
  try {
    if (raw === null) return { storageOkay: true };
    // Only trusted shape is restored; corrupt or unfamiliar contents fail
    // closed rather than removing the guard and enabling another write.
    const value = JSON.parse(raw) as Unknown | null;
    if (
      !value ||
      typeof value.turnId !== "string" ||
      !value.turnId ||
      !Number.isSafeInteger(value.frontUntilMs) ||
      value.frontUntilMs <= 0 ||
      typeof value.frontDone !== "boolean" ||
      !!value.stop === !!value.resume ||
      (value.knownNotSent !== undefined && (value.knownNotSent !== true || !value.stop))
    )
      return { storageOkay: false };
    if (
      value.stop &&
      (value.stop.hostId !== hostId ||
        value.stop.sessionId !== sessionId ||
        value.stop.turnId !== value.turnId ||
        (value.stop.channel !== "desktop_ipc" && value.stop.channel !== "narrow_ui_stop") ||
        typeof value.stop.generationDigest !== "string" ||
        !value.stop.generationDigest ||
        !validReadReference(value.stop.readReference) ||
        (value.stop.claimed !== undefined &&
          (!value.stop.claimed ||
            typeof value.stop.claimed.attemptId !== "string" ||
            !value.stop.claimed.attemptId ||
            !Number.isSafeInteger(value.stop.claimed.revision) ||
            value.stop.claimed.revision < 1)))
    )
      return { storageOkay: false };
    if (
      value.resume &&
      (typeof value.resume.attemptId !== "string" ||
        !value.resume.attemptId ||
        !Number.isSafeInteger(value.resume.revision) ||
        value.resume.revision < 1)
    )
      return { storageOkay: false };
    const unknown: Unknown = {
      turnId: value.turnId,
      frontUntilMs: value.frontUntilMs,
      frontDone: value.frontDone,
      ...(value.knownNotSent ? { knownNotSent: true as const } : {}),
      ...(value.stop
        ? {
            stop: {
              hostId: value.stop.hostId,
              sessionId: value.stop.sessionId,
              turnId: value.stop.turnId,
              channel: value.stop.channel,
              generationDigest: value.stop.generationDigest,
              readReference: value.stop.readReference,
              ...(value.stop.claimed
                ? {
                    claimed: {
                      attemptId: value.stop.claimed.attemptId,
                      revision: value.stop.claimed.revision,
                    },
                  }
                : {}),
            },
          }
        : {}),
      ...(value.resume
        ? { resume: { attemptId: value.resume.attemptId, revision: value.resume.revision } }
        : {}),
    };
    return { storageOkay: true, unknown };
  } catch {
    return { storageOkay: false };
  }
}

function frontSettled(unknown: Unknown | undefined) {
  return !unknown || unknown.frontDone || unknown.frontUntilMs <= Date.now();
}

interface View {
  scopeKey: string;
  serial: number;
  observationOrder: number;
  storageOkay: boolean;
  previousStopTurnId?: string;
  retiredTurns?: string[];
  pendingDistinctTurnId?: string;
  resumeNotAppliedRef?: StopResumeReference;
  info?: StopEscapeInfo;
  deadline?: number;
  attempt?: StopAttempt;
  attemptFresh: boolean;
  attemptOrigin?: "dedicated" | "receipt" | "caller";
  queuePaused?: boolean;
  queuePauseKnown: boolean;
  queueFactsKey?: string;
  frozen?: StopTarget;
  frozenDeadline?: number;
  stopping: boolean;
  attemptBusy: boolean;
  unknown?: Unknown;
  result: WindowsCodexStopControl["result"];
  reasonCode?: string;
}

const emptyView = (scopeKey = "", serial = 0): View => ({
  scopeKey,
  serial,
  observationOrder: 0,
  storageOkay: false,
  attemptFresh: false,
  queuePauseKnown: false,
  stopping: false,
  attemptBusy: false,
  result: null,
});

// The old read-reference witness proves the old admission cannot proceed
// even after reconnect/route replacement. It is bound to stable scope,
// unlike a still-live confirmation which must match full writer evidence.
function sameStopIdentity(a: StopEvidence, b: StopEvidence): boolean {
  return a.hostId === b.hostId && a.sessionId === b.sessionId && a.turnId === b.turnId;
}

function sameResumeReference(a: StopResumeReference, b: StopResumeReference): boolean {
  return (
    a.hostId === b.hostId &&
    a.sessionId === b.sessionId &&
    a.turnId === b.turnId &&
    a.attemptId === b.attemptId &&
    a.revision === b.revision
  );
}

function sameEvidence(a: StopEvidence, b: StopEvidence): boolean {
  return (
    a.hostId === b.hostId &&
    a.sessionId === b.sessionId &&
    a.turnId === b.turnId &&
    a.channel === b.channel &&
    a.generationDigest === b.generationDigest
  );
}

function belongs(a: StopAttempt | StopTarget, hostId: string, sessionId: string): boolean {
  return a.hostId === hostId && a.sessionId === sessionId;
}

function activeAttempt(a: StopAttempt | undefined): boolean {
  return !!a && a.phase !== "resumed";
}

function freshSignedTarget(view: View, observedTurn?: string | null): StopTarget | undefined {
  const t = view.info?.target;
  if (
    !t ||
    view.info?.available !== true ||
    t.channel !== view.info.channel ||
    (observedTurn && observedTurn !== t.turnId) ||
    (view.deadline ?? 0) <= Date.now() ||
    t.expiresAtMs <= Date.now() ||
    !validReadReference(t.readReference)
  )
    return undefined;
  return t;
}

function candidate(view: View, observedTurn?: string | null): StopTarget | undefined {
  const t = freshSignedTarget(view, observedTurn);
  if (
    !t ||
    !view.storageOkay ||
    view.unknown ||
    activeAttempt(view.attempt) ||
    view.stopping ||
    view.attemptBusy ||
    view.retiredTurns?.includes(t.turnId) ||
    (view.attempt?.phase === "resumed" && view.attempt.turnId === t.turnId)
  )
    return undefined;
  return t;
}

function blockerTurns(view: View): string[] {
  return [
    ...new Set([
      ...(view.unknown ? [view.unknown.turnId] : []),
      ...(view.attempt && activeAttempt(view.attempt) ? [view.attempt.turnId] : []),
    ]),
  ];
}

/** A distinct authoritative target/record is not evidence the earlier Stop
 * succeeded. Retire only its local blocking role; keep a neutral history note
 * and don't permit old-turn ticket replay if a later view goes stale. */
function retireTurns(view: View, turns: string[]): View {
  if (!turns.length) return view;
  return {
    ...view,
    previousStopTurnId: turns[turns.length - 1],
    retiredTurns: [...new Set([...(view.retiredTurns ?? []), ...turns])],
    unknown: view.unknown && turns.includes(view.unknown.turnId) ? undefined : view.unknown,
    result:
      (view.unknown && turns.includes(view.unknown.turnId)) ||
      (!view.unknown && view.attempt && turns.includes(view.attempt.turnId))
        ? null
        : view.result,
    attempt:
      view.attempt && activeAttempt(view.attempt) && turns.includes(view.attempt.turnId)
        ? undefined
        : view.attempt,
    attemptFresh:
      view.attempt && activeAttempt(view.attempt) && turns.includes(view.attempt.turnId)
        ? false
        : view.attemptFresh,
  };
}

function closeInvalidFrozen(view: View, observedTurn?: string | null): View {
  const current = candidate(view, observedTurn);
  if (
    view.frozen &&
    (!current ||
      !sameEvidence(view.frozen, current) ||
      (view.frozenDeadline ?? 0) <= Date.now() ||
      view.frozen.expiresAtMs <= Date.now())
  ) {
    return { ...view, frozen: undefined, frozenDeadline: undefined };
  }
  return view;
}

function transientClaim(attempt: StopAttempt | undefined): attempt is StopAttempt {
  return !!attempt && attempt.phase === "claimed" && !attempt.dispatchDone && !attempt.canResume;
}

function sameClaim(unknown: Unknown, attempt: StopAttempt | undefined): boolean {
  return (
    transientClaim(attempt) &&
    !!unknown.stop?.claimed &&
    unknown.stop.hostId === attempt.hostId &&
    unknown.stop.sessionId === attempt.sessionId &&
    unknown.turnId === attempt.turnId &&
    unknown.stop.channel === attempt.channel &&
    unknown.stop.claimed.attemptId === attempt.attemptId &&
    unknown.stop.claimed.revision === attempt.revision
  );
}

function applyAttempt(view: View, attempt: StopAttempt, origin: "dedicated" | "receipt"): View {
  if (view.attempt?.attemptId === attempt.attemptId && view.attempt.revision > attempt.revision)
    return view;
  // A newly claimed row may be deleted if the final writer gate proves
  // zero writes. Keep the original local read-reference/guard until a
  // durable non-claimed phase or a positive new-target witness. Bind only
  // the exact initial transient observation; never relabel a newer row.
  if (view.unknown?.stop && view.unknown.turnId === attempt.turnId && attempt.phase === "claimed") {
    const stop = view.unknown.stop;
    const unknown =
      transientClaim(attempt) && stop.channel === attempt.channel && !stop.claimed
        ? {
            ...view.unknown,
            stop: {
              ...stop,
              claimed: { attemptId: attempt.attemptId, revision: attempt.revision },
            },
          }
        : view.unknown;
    return { ...view, attempt, attemptFresh: true, attemptOrigin: origin, unknown };
  }
  const establishesUnknown =
    view.unknown?.turnId === attempt.turnId &&
    (!view.unknown.resume ||
      (view.unknown.resume.attemptId === attempt.attemptId &&
        attempt.revision > view.unknown.resume.revision));
  return {
    ...view,
    attempt,
    attemptFresh: true,
    attemptOrigin: origin,
    unknown: establishesUnknown ? undefined : view.unknown,
    result: establishesUnknown ? null : view.result,
  };
}

/** One shared controller per ordinary Windows detail view. It deliberately uses
 * only the caller-specific stop GET for tickets; shared SSE/send-info/frame
 * availability can neither issue nor replace a frozen confirmation. */
export function useWindowsCodexStop(
  enabled: boolean,
  sessionId: string,
  expectedHostId: string | undefined,
  observedTurn?: string | null,
  pairingScope?: string
): WindowsCodexStopControl {
  const epoch = useSyncExternalStore(subscribePairingEpoch, currentPairingEpoch);
  useSyncExternalStore(subscribeIdentityRevision, currentIdentityRevision);
  const hostId = expectedHostId?.trim() ?? "";
  const confirmedHost = currentConfirmedHostId();
  const scopeKey = JSON.stringify([
    enabled,
    epoch,
    pairingScope ?? "",
    hostId,
    sessionId,
    confirmedHost,
  ]);
  const memoryKey = JSON.stringify([epoch, pairingScope ?? "", hostId, sessionId]);
  const storageKey =
    pairingScope?.trim() && hostId && sessionId
      ? STORAGE_PREFIX + JSON.stringify([pairingScope, hostId, sessionId])
      : undefined;
  const [view, setView] = useState<View>(() => emptyView());
  const live = useRef<View>(emptyView());
  const active = useRef(false);
  const serial = useRef(0);
  const readSeq = useRef(0);
  const readInFlight = useRef<AbortController | null>(null);
  const pendingReadOrder = useRef(0);
  const actionSeq = useRef(0);
  const retireWaitRef = useRef<(() => void) | null>(null);
  const damagedCheck = useRef<{ raw: string | null; id: string } | null>(null);
  const turnRef = useRef<string | null | undefined>(observedTurn);

  const invalidateRead = useCallback(() => {
    ++readSeq.current;
    readInFlight.current?.abort();
    readInFlight.current = null;
    pendingReadOrder.current = 0;
  }, []);

  const scopeValid = useCallback(
    () =>
      enabled &&
      !!hostId &&
      !!sessionId &&
      currentPairingEpoch() === epoch &&
      currentConfirmedHostId() === hostId &&
      active.current &&
      live.current.scopeKey === scopeKey,
    [enabled, epoch, hostId, scopeKey, sessionId]
  );

  const publish = useCallback(
    (desired: View, fromStorage = false): boolean => {
      let next = desired;
      let stored = true;
      // Persist the pending guard before network bytes. Clearing it requires
      // an authoritative outcome or a positive distinct/same-turn witness.
      // Layout initialization loads existing storage instead of modifying it.
      if (
        !fromStorage &&
        next.serial === live.current.serial &&
        next.scopeKey === live.current.scopeKey &&
        next.unknown !== live.current.unknown
      ) {
        try {
          if (!storageKey) throw new Error("missing pairing scope");
          if (next.unknown) sessionStorage.setItem(storageKey, JSON.stringify(next.unknown));
          else sessionStorage.removeItem(storageKey);
          next = { ...next, storageOkay: true };
        } catch {
          stored = false;
          next = {
            ...next,
            unknown: live.current.unknown,
            storageOkay: false,
            result: live.current.unknown ? "uncertain" : next.result,
            stopping: false,
            attemptBusy: false,
            attemptFresh: false,
            reasonCode: "stop_local_guard_unavailable",
            resumeNotAppliedRef: live.current.resumeNotAppliedRef,
          };
        }
      }
      if (next.storageOkay || next.unknown || next.serial !== live.current.serial)
        damagedCheck.current = null;
      live.current = next;
      if (rememberedEpoch === currentPairingEpoch()) {
        if (
          next.unknown ||
          activeAttempt(next.attempt) ||
          next.previousStopTurnId ||
          next.retiredTurns?.length
        )
          unresolvedByScope.set(memoryKey, {
            unknown: next.unknown,
            attempt: next.attempt,
            previousStopTurnId: next.previousStopTurnId,
            retiredTurns: next.retiredTurns,
          });
        else unresolvedByScope.delete(memoryKey);
      }
      setView(next);
      return stored;
    },
    [memoryKey, storageKey]
  );

  useLayoutEffect(() => {
    if (rememberedEpoch !== epoch) {
      unresolvedByScope.clear();
      rememberedEpoch = epoch;
    }
    // The old scope is inactive immediately on cleanup. Invalidate its
    // submission generation before activating a successor, even on re-entry.
    actionSeq.current++;
    active.current = true;
    const memory = unresolvedByScope.get(memoryKey);
    const loaded = loadUnknown(storageKey, hostId, sessionId);
    const unknown = loaded.unknown ?? memory?.unknown;
    const next = {
      ...emptyView(scopeKey, ++serial.current),
      storageOkay: loaded.storageOkay,
      unknown,
      attempt: memory?.attempt,
      previousStopTurnId: memory?.previousStopTurnId,
      retiredTurns: memory?.retiredTurns,
      result: unknown
        ? unknown.knownNotSent
          ? ("not_sent" as const)
          : ("uncertain" as const)
        : null,
      reasonCode: loaded.storageOkay ? undefined : "stop_local_guard_unavailable",
    };
    publish(next);
    return () => {
      active.current = false;
      damagedCheck.current = null;
      invalidateRead();
      retireWaitRef.current?.();
      retireWaitRef.current = null;
    };
  }, [epoch, hostId, invalidateRead, memoryKey, publish, scopeKey, sessionId, storageKey]);

  const runRefresh = useCallback(
    async (manual: boolean) => {
      if (!scopeValid()) return;
      if (readInFlight.current && !manual) return;
      invalidateRead();
      const request = readSeq.current;
      const order = beginWindowsStopObservation();
      pendingReadOrder.current = order;
      const viewSerial = live.current.serial;
      const controller = new AbortController();
      readInFlight.current = controller;
      const timer = setTimeout(() => controller.abort(), READ_DEADLINE_MS);
      // A check follows one observed occurrence, never a revisited view or
      // the same bytes after a failed read / intervening value. No readable
      // valid marker is rewritten or mistaken for damaged storage.
      const inspectGuard =
        !live.current.storageOkay &&
        !live.current.unknown &&
        !live.current.stopping &&
        !live.current.attemptBusy &&
        (manual || !!damagedCheck.current);
      const raw = inspectGuard ? readGuardBytes(storageKey) : undefined;
      if (damagedCheck.current?.raw !== raw) damagedCheck.current = null;
      const restored = inspectGuard ? parseGuard(raw, hostId, sessionId).unknown : undefined;
      if (restored) {
        publish(
          {
            ...live.current,
            unknown: restored,
            storageOkay: true,
            result: restored.knownNotSent ? "not_sent" : "uncertain",
            attemptFresh: false,
          },
          true
        );
      }
      const unresolved = live.current.unknown;
      const canReadOriginal =
        !live.current.stopping && !live.current.attemptBusy && frontSettled(unresolved);
      const previousRef = canReadOriginal ? unresolved?.stop?.readReference : undefined;
      const probingDamage =
        inspectGuard && !unresolved && raw !== undefined && (manual || !!damagedCheck.current);
      const recovery =
        unresolved && canReadOriginal
          ? {
              hostId,
              turnId: unresolved.turnId,
              ...(unresolved.resume ? { attemptId: unresolved.resume.attemptId } : {}),
            }
          : probingDamage
            ? {
                hostId,
                damaged: true as const,
                ...(damagedCheck.current ? { checkId: damagedCheck.current.id } : {}),
              }
            : undefined;
      // A manual refresh supersedes an earlier probe. Background ticks never
      // displace a slower healthy read; an actually hung read releases at 10s.
      const snapshot = await Promise.race([
        (recovery
          ? fetchCodexStopEscape(sessionId, controller.signal, previousRef, recovery)
          : fetchCodexStopEscape(sessionId, controller.signal, previousRef)
        ).catch(() => null),
        new Promise<null>((resolve) =>
          controller.signal.addEventListener("abort", () => resolve(null), { once: true })
        ),
      ]);
      clearTimeout(timer);
      if (readInFlight.current === controller) {
        readInFlight.current = null;
        pendingReadOrder.current = 0;
      }
      if (
        !scopeValid() ||
        live.current.serial !== viewSerial ||
        readSeq.current !== request ||
        order < live.current.observationOrder
      )
        return;
      let next = { ...live.current, observationOrder: order };
      if (!snapshot) {
        publish({
          ...next,
          info: undefined,
          deadline: undefined,
          frozen: undefined,
          frozenDeadline: undefined,
          attemptFresh: false,
          queuePauseKnown: false,
          queueFactsKey: undefined,
          reasonCode: "stop_target_unverified",
        });
        return;
      }
      let repairedGuard = false;
      if (
        probingDamage &&
        storageKey &&
        !next.storageOkay &&
        !next.unknown &&
        !next.stopping &&
        !next.attemptBusy
      ) {
        const currentRaw = readGuardBytes(storageKey);
        if (currentRaw === undefined || currentRaw !== raw) {
          damagedCheck.current = null;
        } else if (
          !snapshot.stopAttempt &&
          !snapshot.stopEscape.target &&
          snapshot.stopEscape.available === false &&
          snapshot.clearDamagedGuard?.hostId === hostId &&
          snapshot.clearDamagedGuard?.sessionId === sessionId
        ) {
          try {
            sessionStorage.removeItem(storageKey); // local only; neither a receipt nor a permission
            next = { ...next, storageOkay: true, result: null };
            repairedGuard = true;
          } catch {
            /* keep read-only until storage is writable */
          }
          damagedCheck.current = null;
        } else if (snapshot.damagedCheckId) {
          damagedCheck.current = { raw: currentRaw, id: snapshot.damagedCheckId };
        }
      }
      const rawTarget = snapshot.stopEscape.target;
      const target = rawTarget && belongs(rawTarget, hostId, sessionId) ? rawTarget : undefined;
      next = {
        ...next,
        info:
          rawTarget && !target
            ? { ...snapshot.stopEscape, target: undefined, available: false }
            : snapshot.stopEscape,
        deadline: target ? Math.min(target.expiresAtMs, Date.now() + TICKET_MS) : undefined,
        attemptFresh: false,
        queuePaused: snapshot.queuePaused,
        queuePauseKnown: typeof snapshot.queuePaused === "boolean",
        queueFactsKey: JSON.stringify([
          snapshot.queuePaused ?? null,
          snapshot.barrierBlocked ?? null,
          snapshot.localQueuedCount ?? null,
        ]),
        reasonCode: repairedGuard ? "stop_previous_target_retired" : snapshot.stopEscape.reasonCode,
      };
      if (snapshot.stopAttempt && belongs(snapshot.stopAttempt, hostId, sessionId)) {
        if (
          next.attempt?.attemptId === snapshot.stopAttempt.attemptId &&
          next.attempt.revision > snapshot.stopAttempt.revision
        ) {
          next = {
            ...next,
            queuePaused: live.current.queuePaused,
            queuePauseKnown: false,
            queueFactsKey: undefined,
          };
        } else {
          const canonical = snapshot.stopAttempt;
          const priorTurns = blockerTurns(next).filter((turn) => turn !== canonical.turnId);
          if (
            activeAttempt(canonical) &&
            !next.stopping &&
            !next.attemptBusy &&
            frontSettled(next.unknown)
          )
            next = retireTurns(next, priorTurns);
          next = applyAttempt(next, canonical, "dedicated");
        }
      } else if (
        !snapshot.stopAttempt &&
        !rawTarget &&
        !snapshot.stopEscape.available &&
        !next.stopping &&
        !next.attemptBusy &&
        frontSettled(next.unknown) &&
        next.unknown?.stop &&
        previousRef === next.unknown.stop.readReference &&
        snapshot.pastStopGuard?.readReference === previousRef &&
        snapshot.pastStopGuard?.hostId === hostId &&
        snapshot.pastStopGuard?.sessionId === sessionId &&
        snapshot.pastStopGuard?.turnId === next.unknown.turnId &&
        (!activeAttempt(next.attempt) || sameClaim(next.unknown, next.attempt))
      ) {
        // Clear only this local no-longer-admissible reference. Not a receipt or new authority.
        next = {
          ...next,
          previousStopTurnId: next.unknown.turnId,
          unknown: undefined,
          result: null,
          attempt: undefined,
          attemptFresh: false,
          attemptOrigin: undefined,
        };
      } else if (!snapshot.stopAttempt) {
        const signed = freshSignedTarget(next, turnRef.current);
        const oldTurns = blockerTurns(next);
        if (
          signed &&
          oldTurns.length &&
          !next.retiredTurns?.includes(signed.turnId) &&
          oldTurns.every((turn) => turn !== signed.turnId)
        ) {
          if (next.stopping || next.attemptBusy) {
            next = { ...next, pendingDistinctTurnId: signed.turnId };
          } else if (frontSettled(next.unknown)) {
            next = retireTurns(next, oldTurns);
          }
        } else if (
          signed &&
          !next.stopping &&
          !next.attemptBusy &&
          frontSettled(next.unknown) &&
          !next.retiredTurns?.includes(signed.turnId)
        ) {
          const prior = next.attempt;
          const temporary = transientClaim(prior) && prior.turnId === signed.turnId;
          if (!next.unknown && temporary) {
            // Another observer may have seen a short-lived claim that never
            // reached a writer. The fresh same-turn signature excludes any
            // extant hold/tombstone. Only a transient claimed observation
            // can retire this way; durable phases never do.
            next = {
              ...next,
              previousStopTurnId: prior.turnId,
              attempt: undefined,
              attemptOrigin: undefined,
              attemptFresh: false,
            };
          } else if (
            next.unknown?.stop &&
            previousRef &&
            previousRef === next.unknown.stop.readReference &&
            (next.unknown.knownNotSent ||
              snapshot.previousStopTargetNoLongerAdmissible === previousRef) &&
            signed.readReference !== previousRef &&
            sameStopIdentity(next.unknown.stop, signed) &&
            (!activeAttempt(prior) || temporary)
          ) {
            // A positive same-scope witness (or our explicit not_sent
            // receipt plus a freshly signed target) settles only the old
            // local admission guard, not any other attempt's outcome.
            const ownClaim = sameClaim(next.unknown, prior);
            next = {
              ...next,
              previousStopTurnId: next.unknown.turnId,
              unknown: undefined,
              result: next.unknown.knownNotSent ? "not_sent" : null,
              ...(ownClaim
                ? { attempt: undefined, attemptOrigin: undefined, attemptFresh: false }
                : {}),
            };
          }
        }
      }
      // Missing GET record is not proof that dispatch or dedicated Resume completed.
      if ((next.unknown || activeAttempt(next.attempt)) && !next.attemptFresh) {
        next = { ...next, queuePaused: true, queuePauseKnown: false };
      }
      publish(closeInvalidFrozen(next, turnRef.current));
    },
    [hostId, invalidateRead, publish, scopeValid, sessionId, storageKey]
  );

  const renderSerial = view.serial;
  const refresh = useCallback(async () => {
    if (live.current.serial === renderSerial) await runRefresh(true);
  }, [renderSerial, runRefresh]);

  useLayoutEffect(() => {
    if (turnRef.current === observedTurn) return;
    turnRef.current = observedTurn;
    if (!scopeValid()) return;
    // A changed current-turn observation invalidates both frozen confirmation
    // and outstanding GETs from the former observation.
    invalidateRead();
    publish({
      ...live.current,
      info: undefined,
      deadline: undefined,
      frozen: undefined,
      frozenDeadline: undefined,
    });
    void runRefresh(false);
  }, [invalidateRead, observedTurn, publish, runRefresh, scopeValid]);

  useEffect(() => {
    if (!enabled || !hostId || !sessionId) return;
    void runRefresh(false);
    const timer = setInterval(() => {
      void runRefresh(false);
    }, POLL_MS);
    return () => clearInterval(timer);
  }, [enabled, hostId, runRefresh, sessionId]);

  // Close on deadline even if network goes quiet; confirmation validity is
  // also checked synchronously at the actual button click.
  useEffect(() => {
    const deadline = Math.min(view.deadline ?? Infinity, view.frozenDeadline ?? Infinity);
    if (!Number.isFinite(deadline)) return;
    const timer = setTimeout(
      () => {
        if (!scopeValid()) return;
        const current = live.current;
        let next = closeInvalidFrozen(current, turnRef.current);
        if ((next.deadline ?? 0) <= Date.now())
          next = {
            ...next,
            info: undefined,
            deadline: undefined,
            reasonCode: "stop_target_token_invalid",
          };
        publish(next);
      },
      Math.max(0, deadline - Date.now())
    );
    return () => clearTimeout(timer);
  }, [publish, scopeValid, view.deadline, view.frozenDeadline]);

  const visible =
    view.scopeKey === scopeKey && currentConfirmedHostId() === hostId && enabled
      ? view
      : emptyView(scopeKey, view.serial);
  // Retain callbacks as bound to one committed render, not merely identical
  // host/session strings that could be revisited after a route transition.
  const renderedSerial = visible.serial;
  const renderedFrozen = visible.frozen;
  const validView = useCallback(
    () => scopeValid() && live.current.serial === renderedSerial,
    [renderedSerial, scopeValid]
  );

  /** Caller-specific thread/send-info reads can retract an older permission,
   * never issue one. Request-start order fences out older delayed responses. */
  const observeCallerStop = useCallback(
    (order: number, info: StopEscapeInfo, attempt?: StopAttempt) => {
      if (!validView() || !Number.isSafeInteger(order) || order <= live.current.observationOrder)
        return;
      const current = live.current;
      const heldTarget = current.frozen ?? current.info?.target;
      const incoming = info.target;
      const contradicts = !!heldTarget && (!incoming || !sameEvidence(heldTarget, incoming));
      const contradictsAttempt =
        activeAttempt(current.attempt) && info.available === true && !!incoming;
      if (info.available === true && !attempt && !contradicts && !contradictsAttempt) return;
      if (pendingReadOrder.current && pendingReadOrder.current <= order) invalidateRead();
      let next = {
        ...current,
        observationOrder: order,
        info: { ...info, available: false, channel: "none" as const, target: undefined },
        deadline: undefined,
        frozen: undefined,
        frozenDeadline: undefined,
        reasonCode:
          info.available === false
            ? (info.reasonCode ?? "stop_target_unverified")
            : attempt
              ? "stop_attempt_exists"
              : "stop_target_unverified",
      } as View;
      // A caller-specific attempt is useful to prevent a fresh Stop, but only
      // the dedicated read or precise action receipt can enable its operations.
      if (attempt && belongs(attempt, hostId, sessionId)) {
        const old = next.attempt;
        if (!old || old.attemptId !== attempt.attemptId || old.revision <= attempt.revision) {
          // This hint doesn't resolve a pending write marker; wait for a
          // dedicated GET's exact attempt or positive old-ticket witness.
          const sameCanonical =
            old &&
            old.attemptId === attempt.attemptId &&
            old.revision === attempt.revision &&
            old.turnId === attempt.turnId &&
            old.channel === attempt.channel &&
            old.phase === attempt.phase &&
            old.reasonCode === attempt.reasonCode &&
            old.dispatchDone === attempt.dispatchDone &&
            old.canReconcile === attempt.canReconcile &&
            old.canResume === attempt.canResume;
          if (!sameCanonical)
            next = { ...next, attempt, attemptFresh: false, attemptOrigin: "caller" };
        }
      } else if (activeAttempt(next.attempt)) {
        next = { ...next, attemptFresh: false };
      }
      publish(next);
    },
    [hostId, invalidateRead, publish, sessionId, validView]
  );

  const openStopConfirmation = useCallback(() => {
    if (!validView()) return;
    const current = live.current;
    if (current.frozen) return;
    const target = candidate(current, turnRef.current);
    if (!target || !belongs(target, hostId, sessionId)) return;
    publish({ ...current, frozen: { ...target }, frozenDeadline: current.deadline });
  }, [hostId, publish, sessionId, validView]);

  const cancelStopConfirmation = useCallback(() => {
    if (!validView() || !live.current.frozen || live.current.frozen !== renderedFrozen) return;
    publish({ ...live.current, frozen: undefined, frozenDeadline: undefined });
  }, [publish, renderedFrozen, validView]);

  /** One invocation per explicit action. Deadline settles only the local wait;
   * no abort of a possibly entered desktop writer, retry, fallback or resume. */
  const perform = useCallback(
    async (
      kind: "stop" | "reconcile" | "resume",
      source: StopTarget | StopAttempt,
      request: () => Promise<InterruptTurnResult>
    ) => {
      if (!validView()) return;
      const myAction = ++actionSeq.current;
      invalidateRead();
      const starting = live.current;
      let unknown = starting.unknown;
      if (kind === "stop") {
        if (
          !("readReference" in source) ||
          !validReadReference(source.readReference) ||
          !starting.storageOkay
        )
          return;
        const stop = {
          hostId: source.hostId,
          sessionId: source.sessionId,
          turnId: source.turnId,
          channel: source.channel,
          generationDigest: source.generationDigest,
          readReference: source.readReference,
        };
        unknown = {
          turnId: source.turnId,
          stop,
          frontUntilMs: Date.now() + FRONT_MS,
          frontDone: false,
        };
      } else if (kind === "resume" && "attemptId" in source) {
        if (!starting.storageOkay) return;
        unknown = {
          turnId: source.turnId,
          resume: { attemptId: source.attemptId, revision: source.revision },
          frontUntilMs: Date.now() + FRONT_MS,
          frontDone: false,
        };
      }
      const stored = publish({
        ...starting,
        frozen: undefined,
        frozenDeadline: undefined,
        info: undefined,
        deadline: undefined,
        pendingDistinctTurnId: undefined,
        resumeNotAppliedRef: undefined,
        unknown,
        stopping: kind === "stop",
        attemptBusy: kind !== "stop",
        result: kind === "stop" ? null : starting.result,
        reasonCode: undefined,
      });
      if (!stored) return; // no durable pending marker = no network write.

      let timer: ReturnType<typeof setTimeout> | undefined;
      let retire: (() => void) | undefined;
      const outcome = await Promise.race([
        request().then(
          (value) => ({ value }),
          () => ({ value: null })
        ),
        new Promise<{ value: null }>((resolve) => {
          retire = () => resolve({ value: null });
          retireWaitRef.current = retire;
          timer = setTimeout(retire, FRONT_MS);
        }),
      ]);
      if (timer !== undefined) clearTimeout(timer);
      if (retireWaitRef.current === retire) retireWaitRef.current = null;
      if (!validView() || actionSeq.current !== myAction) return;
      invalidateRead();
      const response = outcome.value;
      let next: View = { ...live.current, stopping: false, attemptBusy: false };
      if (next.unknown && kind !== "reconcile")
        next = { ...next, unknown: { ...next.unknown, frontDone: true } };
      const finalizeAction = (value: View) => {
        if (value.pendingDistinctTurnId && value.pendingDistinctTurnId !== source.turnId) {
          // A signed distinct target appeared while this physical POST was
          // outstanding. Don't expose an old receipt as a current action, or
          // authorize the new target from a pre-completion read.
          value = {
            ...value,
            info: undefined,
            deadline: undefined,
            pendingDistinctTurnId: undefined,
            attemptFresh: false,
            queuePauseKnown: false,
            queueFactsKey: undefined,
          };
        }
        publish(value);
      };
      if (
        next.attempt &&
        activeAttempt(next.attempt) &&
        next.attempt.attemptId !== starting.attempt?.attemptId &&
        (next.attempt.turnId !== source.turnId ||
          ("attemptId" in source && next.attempt.attemptId !== source.attemptId))
      ) {
        // An authoritative newer canonical record arrived while our request
        // waited. The older receipt cannot overwrite it, regardless of phase.
        if (next.attempt.turnId !== source.turnId && next.attemptOrigin === "dedicated")
          next = retireTurns(next, [source.turnId]);
        else if (next.unknown) next = { ...next, result: "uncertain" };
        finalizeAction(next);
        return;
      }
      const resultAttempt = response?.stopAttempt;
      const exactAttempt =
        resultAttempt &&
        belongs(resultAttempt, hostId, sessionId) &&
        resultAttempt.turnId === source.turnId &&
        (!("attemptId" in source) ||
          (resultAttempt.attemptId === source.attemptId &&
            resultAttempt.revision >= source.revision));
      if (exactAttempt && resultAttempt) {
        // GET observed a newer durable revision during this HTTP call. Do not
        // regress its phase, revision, queue facts or eligibility on the response.
        if (
          next.attempt?.attemptId === resultAttempt.attemptId &&
          next.attempt.revision > resultAttempt.revision
        ) {
          finalizeAction(next);
          return;
        }
        next = applyAttempt(next, resultAttempt, "receipt");
        next = {
          ...next,
          reasonCode: response?.reasonCode ?? resultAttempt.reasonCode,
          queuePaused: response?.queuePaused,
          queuePauseKnown:
            response?.queuePauseKnown !== false && typeof response?.queuePaused === "boolean",
        };
      } else if (
        kind === "resume" &&
        "attemptId" in source &&
        response?.ok === false &&
        response.uncertain === false &&
        response.resumeDelivery === "not_applied" &&
        !!response.resumeReference &&
        !response.stopAttempt &&
        sameResumeReference(source, response.resumeReference) &&
        next.unknown?.turnId === source.turnId &&
        next.unknown.resume?.attemptId === source.attemptId &&
        next.unknown.resume.revision === source.revision
      ) {
        // This authenticated, exact scoped receipt proves the *requested*
        // Resume did not commit. Preserve the hold and its canonical
        // record; it is not a new permission to Resume. invalidateRead()
        // above fences every pre-receipt GET. An explicit later dedicated
        // read must restore same-revision eligibility before a new click.
        next = {
          ...next,
          unknown: undefined,
          result: null,
          resumeNotAppliedRef: {
            hostId: source.hostId,
            sessionId: source.sessionId,
            turnId: source.turnId,
            attemptId: source.attemptId,
            revision: source.revision,
          },
          attemptFresh: false,
          queuePauseKnown: false,
          info: undefined,
          deadline: undefined,
          reasonCode: "stop_resume_not_applied",
        };
      } else if (kind === "stop" && response?.delivery === "not_sent") {
        // Zero is definitive for our request, not for another device's
        // observed claim. Keep the reference until a freshly signed target
        // allows the old exact transient observation to retire.
        const guard =
          next.unknown?.stop &&
          transientClaim(next.attempt) &&
          next.attempt.turnId === source.turnId
            ? { ...next.unknown, knownNotSent: true as const, frontDone: true }
            : undefined;
        next = {
          ...next,
          unknown: guard,
          result: "not_sent",
          attemptFresh: guard ? false : next.attemptFresh,
          reasonCode: response.reasonCode ?? undefined,
        };
      } else if (
        kind !== "reconcile" &&
        !next.unknown &&
        next.attemptFresh &&
        next.attempt?.turnId === source.turnId
      ) {
        // A caller-scoped GET already established the durable record while
        // this transport was waiting. Keep that evidence, not receipt guesses.
        next = { ...next, result: null };
      } else {
        next = { ...next, reasonCode: response?.reasonCode ?? "stop_dispatch_unconfirmed" };
        if (kind !== "reconcile" || next.unknown)
          next = { ...next, result: "uncertain", queuePaused: true, queuePauseKnown: false };
        // The failed attempt operation doesn't authorize another click on stale
        // data. A matching authoritative GET can enable a fresh explicit check.
        next = { ...next, attemptFresh: false };
      }
      finalizeAction(next);
      // Polling is read-only. Don't chain a second action; refresh on next tick
      // or explicit user request rather than assume HTTP receipt is terminal.
    },
    [hostId, invalidateRead, publish, sessionId, validView]
  );

  const confirmStop = useCallback(async () => {
    if (!validView()) return;
    const current = live.current;
    const frozen = current.frozen;
    if (!frozen || frozen !== renderedFrozen) return;
    const target = candidate(current, turnRef.current);
    if (
      !target ||
      !sameEvidence(frozen, target) ||
      !belongs(frozen, hostId, sessionId) ||
      frozen.expiresAtMs <= Date.now() ||
      (current.frozenDeadline ?? 0) <= Date.now()
    ) {
      publish({ ...current, frozen: undefined, frozenDeadline: undefined });
      return;
    }
    await perform("stop", frozen, () => interruptWindowsCodexTurn(frozen));
  }, [hostId, perform, publish, renderedFrozen, sessionId, validView]);

  const operateAttempt = useCallback(
    async (kind: "resume" | "reconcile") => {
      if (!validView()) return;
      const current = live.current;
      const a = current.attempt;
      const rendered = visible.attempt;
      if (
        !a ||
        !rendered ||
        a.attemptId !== rendered.attemptId ||
        a.revision !== rendered.revision ||
        a.hostId !== rendered.hostId ||
        a.sessionId !== rendered.sessionId ||
        a.turnId !== rendered.turnId ||
        a.channel !== rendered.channel ||
        a.phase !== rendered.phase ||
        !belongs(a, hostId, sessionId) ||
        !current.attemptFresh ||
        current.stopping ||
        current.attemptBusy ||
        !activeAttempt(a)
      )
        return;
      if (
        kind === "resume" &&
        (!current.storageOkay ||
          !a.canResume ||
          !a.dispatchDone ||
          current.unknown ||
          (a.phase !== "interrupted" && a.phase !== "terminal_verified"))
      )
        return;
      if (kind === "reconcile" && !a.canReconcile) return;
      await perform(kind, a, () =>
        kind === "resume" ? resumeWindowsStopAttempt(a) : reconcileWindowsStopAttempt(a)
      );
    },
    [hostId, perform, sessionId, validView, visible.attempt]
  );

  const a = visible.attempt;
  const attempt =
    a && (!visible.storageOkay || !visible.attemptFresh || visible.unknown)
      ? { ...a, canResume: false, canReconcile: visible.attemptFresh && a.canReconcile }
      : a;
  const canStop = !!candidate(visible, observedTurn);
  const reasonCode = !visible.storageOkay
    ? "stop_local_guard_unavailable"
    : activeAttempt(visible.attempt) && !visible.reasonCode
      ? "stop_attempt_exists"
      : !canStop && visible.info?.available && !visible.reasonCode
        ? "stop_target_unverified"
        : visible.reasonCode;
  return {
    info: visible.info,
    attempt,
    attemptFresh: visible.attemptFresh || visible.attempt?.phase === "resumed",
    previousStopTurnId: visible.previousStopTurnId,
    queuePaused: visible.queuePaused,
    queuePauseKnown: visible.queuePauseKnown,
    queueFactsKey: visible.queueFactsKey,
    resumeNotApplied:
      !!visible.resumeNotAppliedRef && !!a && sameResumeReference(visible.resumeNotAppliedRef, a),
    canStop,
    confirmation: visible.frozen ?? null,
    openStopConfirmation,
    cancelStopConfirmation,
    confirmStop,
    stopping: visible.stopping,
    result: visible.result,
    refresh,
    observeCallerStop,
    reconcile: () => operateAttempt("reconcile"),
    resume: () => operateAttempt("resume"),
    attemptBusy: visible.attemptBusy,
    reasonCode,
  };
}
