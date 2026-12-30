// Only the dedicated Stop GET may grant a ticket. Other authenticated,
// caller-specific GETs may revoke an older displayed confirmation. Order at
// request start (not at arrival) so delayed reads cannot restore stale rights.
import type { StopEscapeInfo } from "./codexIpcApi";
import { currentPairingEpoch } from "./pairing-epoch";

let sequence = 0;
export const beginWindowsStopObservation = (): number => ++sequence;

export interface WindowsCallerStop {
  order: number;
  pairingEpoch: number;
  hostId: string;
  sessionId: string;
  pairingScope?: string;
  info: StopEscapeInfo;
  attempt?: unknown;
}
const listeners = new Set<(value: WindowsCallerStop) => void>();
export function subscribeWindowsCallerStop(fn: (value: WindowsCallerStop) => void): () => void {
  listeners.add(fn);
  return () => {
    listeners.delete(fn);
  };
}
export function beginCallerStopRead(hostId: string, sessionId: string) {
  return {
    order: beginWindowsStopObservation(),
    pairingEpoch: currentPairingEpoch(),
    hostId,
    sessionId,
  };
}
export function reportCallerStopRead(
  start: ReturnType<typeof beginCallerStopRead>,
  body: {
    hostId?: string;
    pairingScope?: string;
    stopEscape?: StopEscapeInfo;
    stopAttempt?: unknown;
  }
): void {
  if (
    !body.stopEscape ||
    !start.hostId ||
    (body.hostId && start.hostId !== body.hostId) ||
    start.pairingEpoch !== currentPairingEpoch()
  )
    return;
  for (const listener of listeners)
    listener({
      ...start,
      pairingScope: body.pairingScope,
      info: body.stopEscape,
      attempt: body.stopAttempt,
    });
}
