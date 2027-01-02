import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useWindowsCodexStop } from "@/mobile/useWindowsCodexStop";
import { rememberConfirmedHostId } from "@/mobile/api";
import { advancePairingEpoch } from "@/mobile/pairing-epoch";
import { beginWindowsStopObservation } from "@/mobile/windowsStopObservation";
import {
  fetchCodexStopEscape,
  interruptWindowsCodexTurn,
  reconcileWindowsStopAttempt,
  resumeWindowsStopAttempt,
  type CodexStopEscapeSnapshot,
  type InterruptTurnResult,
  type StopAttempt,
  type StopTarget,
} from "@/mobile/codexIpcApi";

vi.mock("@/mobile/codexIpcApi", () => ({
  fetchCodexStopEscape: vi.fn(),
  interruptWindowsCodexTurn: vi.fn(),
  reconcileWindowsStopAttempt: vi.fn(),
  resumeWindowsStopAttempt: vi.fn(),
}));

const ticket = (over: Partial<StopTarget> = {}): StopTarget => ({
  hostId: "h",
  sessionId: "s",
  turnId: "t1",
  channel: "desktop_ipc",
  generationDigest: "g",
  token: "nonce1",
  readReference: "a".repeat(64),
  expiresAtMs: Date.now() + 15000,
  ...over,
});
const available = (target = ticket()): CodexStopEscapeSnapshot => ({
  stopEscape: { available: true, channel: target.channel, requiresAxPermission: false, target },
  queuePaused: false,
});
const unavailable: CodexStopEscapeSnapshot = {
  stopEscape: {
    available: false,
    channel: "none",
    requiresAxPermission: false,
    reasonCode: "stop_target_unverified",
  },
};
const attempt = (over: Partial<StopAttempt> = {}): StopAttempt => ({
  hostId: "h",
  sessionId: "s",
  turnId: "t1",
  attemptId: "a",
  revision: 1,
  channel: "desktop_ipc",
  phase: "accepted",
  dispatchDone: true,
  reasonCode: "accepted",
  canReconcile: true,
  canResume: false,
  ...over,
});
const reply = (a: StopAttempt): InterruptTurnResult => ({
  ok: true,
  uncertain: false,
  interruptedTurnId: null,
  expectedTurnId: null,
  stopAttempt: a,
  queuePaused: true,
});
function deferred<T>() {
  let resolve!: (v: T) => void;
  const promise = new Promise<T>((r) => {
    resolve = r;
  });
  return { promise, resolve };
}
const mount = () =>
  renderHook(
    ({ sid, turn }: { sid: string; turn: string | null }) =>
      useWindowsCodexStop(true, sid, "h", turn, "test-device"),
    { initialProps: { sid: "s", turn: "t1" } }
  );
async function flush() {
  await act(async () => {});
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.resetAllMocks();
  sessionStorage.clear();
  advancePairingEpoch();
  rememberConfirmedHostId("h");
  vi.mocked(fetchCodexStopEscape).mockImplementation(async () => available());
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe("stop239 shared Windows stop", () => {
  it("recovers a lost Stop on an idle turn only from exact host non-admission, even after reload", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    vi.mocked(interruptWindowsCodexTurn).mockRejectedValue(new Error("offline"));
    await act(async () => h.result.current.confirmStop());
    h.unmount();
    advancePairingEpoch();
    const witness = {
      hostId: "h",
      sessionId: "s",
      turnId: "t1",
      readReference: ticket().readReference!,
    };
    const idle = { ...unavailable, queuePaused: false };
    vi.mocked(fetchCodexStopEscape).mockResolvedValue(idle);
    const r = mount();
    await flush();
    expect(r.result.current.result).toBe("uncertain");
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...idle,
      pastStopGuard: { ...witness, turnId: "wrong" },
    });
    await act(async () => r.result.current.refresh());
    expect(r.result.current.result).toBe("uncertain");
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({ ...idle, pastStopGuard: witness });
    await act(async () => r.result.current.refresh());
    expect(r.result.current.result).toBeNull();
    expect(r.result.current.queuePauseKnown).toBe(true);
    expect(r.result.current.canStop).toBe(false);
    expect(sessionStorage.length).toBe(0);
    expect(interruptWindowsCodexTurn).toHaveBeenCalledTimes(1);
    expect(resumeWindowsStopAttempt).not.toHaveBeenCalled();
  });

  it("lost Resume retrieves its exact persisted tombstone even after reload without an active turn", async () => {
    const held = attempt({ phase: "terminal_verified", canResume: true, canReconcile: false });
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({ ...unavailable, stopAttempt: held });
    const h = mount();
    await flush();
    vi.mocked(resumeWindowsStopAttempt).mockRejectedValue(new Error("lost reply"));
    await act(async () => h.result.current.resume());
    h.unmount();
    advancePairingEpoch();
    vi.mocked(fetchCodexStopEscape).mockImplementation(
      async (_session, _signal, _previous, recovery) =>
        recovery?.hostId === "h" && recovery.turnId === "t1" && recovery.attemptId === "a"
          ? {
              ...unavailable,
              stopAttempt: { ...held, phase: "resumed", revision: 2, canResume: false },
              queuePaused: true,
            }
          : unavailable
    );
    const r = mount();
    await flush();
    expect(r.result.current.attempt?.phase).toBe("resumed");
    expect(r.result.current.queuePaused).toBe(true); // unrelated manual pause
    expect(r.result.current.result).toBeNull();
    expect(sessionStorage.length).toBe(0);
    expect(resumeWindowsStopAttempt).toHaveBeenCalledTimes(1);
  });

  it("manual refresh repairs a corrupt tab guard only after the host proves no old admission or hold", async () => {
    const key = "tuvis:windows-stop-pending-v1:" + JSON.stringify(["test-device", "h", "s"]);
    sessionStorage.setItem(key, "broken");
    vi.mocked(fetchCodexStopEscape).mockResolvedValue(unavailable);
    const h = mount();
    await flush();
    await act(async () => h.result.current.refresh());
    expect(h.result.current.canStop).toBe(false);
    expect(sessionStorage.getItem(key)).toBe("broken");
    vi.mocked(fetchCodexStopEscape).mockImplementation(async (_s, _signal, _prev, recovery) =>
      recovery && "damaged" in recovery && recovery.damaged
        ? recovery.checkId === "r:" + "d".repeat(32)
          ? { ...unavailable, clearDamagedGuard: { hostId: "h", sessionId: "s" } }
          : { ...unavailable, damagedCheckId: "r:" + "d".repeat(32) }
        : available()
    );
    await act(async () => h.result.current.refresh());
    expect(sessionStorage.getItem(key)).toBe("broken");
    // A background poll settles the explicitly started check even if the other GETs keep issuing tickets.
    await act(async () => vi.advanceTimersByTimeAsync(2500));
    expect(sessionStorage.getItem(key)).toBeNull();
    expect(h.result.current.canStop).toBe(false);
    await act(async () => h.result.current.refresh());
    expect(h.result.current.canStop).toBe(true);
    expect(interruptWindowsCodexTurn).not.toHaveBeenCalled();
  });

  const recordKey = "tuvis:windows-stop-pending-v1:" + JSON.stringify(["test-device", "h", "s"]);
  const checkId = "r:" + "1".repeat(32);
  it.each(["broken", null])(
    "never carries the first check into the same scope on re-entry (%s)",
    async (raw) => {
      if (raw !== null) sessionStorage.setItem(recordKey, raw);
      let blocked = raw === null;
      const read = Storage.prototype.getItem;
      const spy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (
        this: Storage,
        k
      ) {
        if (blocked && k === recordKey) throw new Error("access denied");
        return read.call(this, k);
      });
      try {
        vi.mocked(fetchCodexStopEscape).mockImplementation(async (_s, _signal, _ref, recovery) =>
          recovery && "damaged" in recovery
            ? recovery.checkId === checkId
              ? { ...unavailable, clearDamagedGuard: { hostId: "h", sessionId: "s" } }
              : { ...unavailable, damagedCheckId: checkId }
            : unavailable
        );
        const h = renderHook(
          (enabled: boolean) => useWindowsCodexStop(enabled, "s", "h", "t1", "test-device"),
          { initialProps: true }
        );
        await flush();
        blocked = false;
        await act(async () => h.result.current.refresh());
        blocked = raw === null;
        h.rerender(false);
        h.rerender(true);
        await flush();
        blocked = false;
        vi.mocked(fetchCodexStopEscape).mockClear();
        await act(async () => h.result.current.refresh());
        expect(vi.mocked(fetchCodexStopEscape).mock.lastCall?.[3]).toEqual({
          hostId: "h",
          damaged: true,
        });
        expect(h.result.current.reasonCode).toBe("stop_local_guard_unavailable");
        expect(interruptWindowsCodexTurn).not.toHaveBeenCalled();
      } finally {
        spy.mockRestore();
      }
    }
  );

  it("rejects a delayed old-cohort clear and stale refresh callback on re-entry", async () => {
    sessionStorage.setItem(recordKey, "broken");
    vi.mocked(fetchCodexStopEscape).mockResolvedValue(unavailable);
    const h = renderHook(
      (enabled: boolean) => useWindowsCodexStop(enabled, "s", "h", "t1", "test-device"),
      { initialProps: true }
    );
    await flush();
    const old = deferred<CodexStopEscapeSnapshot | null>();
    vi.mocked(fetchCodexStopEscape).mockResolvedValueOnce({
      ...unavailable,
      damagedCheckId: checkId,
    });
    const firstRefresh = h.result.current.refresh;
    await act(async () => firstRefresh());
    vi.mocked(fetchCodexStopEscape).mockImplementationOnce(() => old.promise);
    act(() => {
      void firstRefresh();
    });
    h.rerender(false);
    h.rerender(true);
    await flush();
    vi.mocked(fetchCodexStopEscape).mockClear();
    await act(async () => firstRefresh());
    await act(async () =>
      old.resolve({ ...unavailable, clearDamagedGuard: { hostId: "h", sessionId: "s" } })
    );
    expect(fetchCodexStopEscape).not.toHaveBeenCalled();
    expect(sessionStorage.getItem(recordKey)).toBe("broken");
    expect(h.result.current.reasonCode).toBe("stop_local_guard_unavailable");
  });

  it("discards the damaged cohort after a storage read fails even if the same bytes return", async () => {
    sessionStorage.setItem(recordKey, "broken");
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({ ...unavailable, damagedCheckId: checkId });
    const h = mount();
    await flush();
    await act(async () => h.result.current.refresh());
    const spy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("denied");
    });
    try {
      await act(async () => h.result.current.refresh());
    } finally {
      spy.mockRestore();
    }
    await act(async () => h.result.current.refresh());
    expect(vi.mocked(fetchCodexStopEscape).mock.lastCall?.[3]).toEqual({
      hostId: "h",
      damaged: true,
    });
    expect(sessionStorage.getItem(recordKey)).toBe("broken");
  });

  it.each(["stop", "resume"] as const)(
    "recovers the intact %s anchor on the same page after storage returns",
    async (kind) => {
      const guard = {
        turnId: "t1",
        frontDone: true,
        frontUntilMs: Date.now(),
        ...(kind === "stop"
          ? {
              stop: {
                hostId: "h",
                sessionId: "s",
                turnId: "t1",
                channel: "desktop_ipc",
                generationDigest: "g",
                readReference: "a".repeat(64),
              },
            }
          : { resume: { attemptId: "a", revision: 1 } }),
      };
      sessionStorage.setItem(recordKey, JSON.stringify(guard));
      const spy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
        throw new Error("denied");
      });
      vi.mocked(fetchCodexStopEscape).mockResolvedValue(unavailable);
      const h = mount();
      try {
        await flush();
      } finally {
        spy.mockRestore();
      }
      expect(h.result.current.reasonCode).toBe("stop_local_guard_unavailable");
      await act(async () => h.result.current.refresh());
      expect(vi.mocked(fetchCodexStopEscape).mock.lastCall?.[3]).toEqual({
        hostId: "h",
        turnId: "t1",
        ...(kind === "resume" ? { attemptId: "a" } : {}),
      });
      expect(h.result.current.result).toBe("uncertain");
      expect(sessionStorage.getItem(recordKey)).toBe(JSON.stringify(guard));
      vi.mocked(fetchCodexStopEscape).mockResolvedValue(
        kind === "stop"
          ? {
              ...unavailable,
              pastStopGuard: {
                hostId: "h",
                sessionId: "s",
                turnId: "t1",
                readReference: "a".repeat(64),
              },
            }
          : { ...unavailable, stopAttempt: attempt({ phase: "resumed", revision: 2 }) }
      );
      await act(async () => h.result.current.refresh());
      expect(h.result.current.result).toBeNull();
      expect(sessionStorage.getItem(recordKey)).toBeNull();
      expect(interruptWindowsCodexTurn).not.toHaveBeenCalled();
      expect(resumeWindowsStopAttempt).not.toHaveBeenCalled();
    }
  );

  it("never offers an inert Resume while a verified hold is blocked by inaccessible storage", async () => {
    sessionStorage.setItem(recordKey, "broken");
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...unavailable,
      stopAttempt: attempt({ phase: "interrupted", canResume: true, canReconcile: false }),
    });
    const h = mount();
    await flush();
    expect(h.result.current.attemptFresh).toBe(true);
    expect(h.result.current.reasonCode).toBe("stop_local_guard_unavailable");
    expect(h.result.current.attempt?.canResume).toBe(false);
    await act(async () => h.result.current.resume());
    expect(resumeWindowsStopAttempt).not.toHaveBeenCalled();
  });

  it("open twice and cancel are zero writes; same evidence new token never replaces frozen token", async () => {
    const h = mount();
    await flush();
    const original = h.result.current;
    const frozen = ticket();
    act(() => {
      original.openStopConfirmation();
      original.openStopConfirmation();
    });
    expect(h.result.current.confirmation?.token).toBe("nonce1");
    vi.mocked(fetchCodexStopEscape).mockResolvedValue(available({ ...frozen, token: "nonce2" }));
    await act(async () => h.result.current.refresh());
    expect(h.result.current.confirmation?.token).toBe("nonce1");
    act(() => h.result.current.cancelStopConfirmation());
    expect(interruptWindowsCodexTurn).not.toHaveBeenCalled();
    act(() => h.result.current.openStopConfirmation());
    expect(h.result.current.confirmation?.token).toBe("nonce2");
    vi.mocked(interruptWindowsCodexTurn).mockResolvedValue(reply(attempt()));
    const confirm = h.result.current.confirmStop;
    await act(async () => {
      await Promise.all([confirm(), confirm()]);
    });
    expect(interruptWindowsCodexTurn).toHaveBeenCalledTimes(1);
    expect(interruptWindowsCodexTurn).toHaveBeenCalledWith(
      expect.objectContaining({ token: "nonce2" })
    );
  });
  it("older availability GET never overwrites latest denial or reopens a confirmation", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    const old = deferred<CodexStopEscapeSnapshot | null>();
    const newer = deferred<CodexStopEscapeSnapshot | null>();
    vi.mocked(fetchCodexStopEscape)
      .mockImplementationOnce(() => old.promise)
      .mockImplementationOnce(() => newer.promise);
    act(() => {
      void h.result.current.refresh();
      void h.result.current.refresh();
    });
    await act(async () => newer.resolve(unavailable));
    expect(h.result.current.confirmation).toBeNull();
    await act(async () => old.resolve(available()));
    expect(h.result.current.canStop).toBe(false);
    await act(async () => h.result.current.confirmStop());
    expect(interruptWindowsCodexTurn).not.toHaveBeenCalled();
  });
  it.each(["generationDigest", "channel", "turnId"] as const)(
    "closes on %s change before confirm",
    async (field) => {
      const h = mount();
      await flush();
      act(() => h.result.current.openStopConfirmation());
      const changed =
        field === "channel"
          ? ticket({ channel: "narrow_ui_stop" })
          : ticket({ [field]: "changed" });
      vi.mocked(fetchCodexStopEscape).mockResolvedValue(available(changed));
      await act(async () => h.result.current.refresh());
      expect(h.result.current.confirmation).toBeNull();
      await act(async () => h.result.current.confirmStop());
      expect(interruptWindowsCodexTurn).not.toHaveBeenCalled();
    }
  );
  it("closes when fresh observed turn or pairing changes, rejects stale callback", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    const confirm = h.result.current.confirmStop;
    h.rerender({ sid: "s", turn: "t2" });
    expect(h.result.current.confirmation).toBeNull();
    await act(async () => confirm());
    h.rerender({ sid: "s", turn: "t1" });
    await flush();
    act(() => h.result.current.openStopConfirmation());
    act(() => advancePairingEpoch());
    await act(async () => confirm());
    expect(interruptWindowsCodexTurn).not.toHaveBeenCalled();
  });
  it("closes expired frozen ticket while fresh polls may supply a different ticket", async () => {
    vi.mocked(fetchCodexStopEscape).mockResolvedValueOnce(
      available(ticket({ expiresAtMs: Date.now() + 50 }))
    );
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    await act(async () => vi.advanceTimersByTimeAsync(51));
    expect(h.result.current.confirmation).toBeNull();
    await act(async () => h.result.current.confirmStop());
    expect(interruptWindowsCodexTurn).not.toHaveBeenCalled();
  });
  it("30s timeout stays unknown after empty GET and ignores late accepted response", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    const pending = deferred<InterruptTurnResult>();
    vi.mocked(interruptWindowsCodexTurn).mockReturnValue(pending.promise);
    vi.mocked(fetchCodexStopEscape).mockResolvedValue(unavailable);
    act(() => {
      void h.result.current.confirmStop();
    });
    await act(async () => vi.advanceTimersByTimeAsync(30000));
    expect(h.result.current.result).toBe("uncertain");
    expect(h.result.current.stopping).toBe(false);
    await act(async () => pending.resolve(reply(attempt())));
    expect(h.result.current.result).toBe("uncertain");
    expect(h.result.current.attempt).toBeUndefined();
    expect(h.result.current.canStop).toBe(false);
    expect(interruptWindowsCodexTurn).toHaveBeenCalledTimes(1);
  });
  it("network failure stays unknown until matching persisted attempt; revision and exact scoped resume", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    vi.mocked(interruptWindowsCodexTurn).mockRejectedValue(new Error("offline"));
    await act(async () => h.result.current.confirmStop());
    expect(h.result.current.result).toBe("uncertain");
    expect(h.result.current.canStop).toBe(false);
    await act(async () => h.result.current.resume());
    expect(resumeWindowsStopAttempt).not.toHaveBeenCalled();
    const verified = attempt({ phase: "terminal_verified", revision: 2, canResume: true });
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...unavailable,
      stopAttempt: verified,
      queuePaused: true,
    });
    await act(async () => h.result.current.refresh());
    expect(h.result.current.attempt).toEqual(verified);
    expect(h.result.current.result).toBeNull();
    vi.mocked(resumeWindowsStopAttempt).mockResolvedValue(
      reply({ ...verified, phase: "resumed", revision: 3, canResume: false, canReconcile: false })
    );
    await act(async () => h.result.current.resume());
    expect(resumeWindowsStopAttempt).toHaveBeenCalledWith(verified);
    expect(h.result.current.attempt?.phase).toBe("resumed");
    expect(h.result.current.queuePaused).toBe(true);
  });
  it("late response across session change cannot affect successor", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    const pending = deferred<InterruptTurnResult>();
    vi.mocked(interruptWindowsCodexTurn).mockReturnValue(pending.promise);
    act(() => {
      void h.result.current.confirmStop();
    });
    vi.mocked(fetchCodexStopEscape).mockResolvedValue(unavailable);
    h.rerender({ sid: "other", turn: null });
    await flush();
    await act(async () => pending.resolve(reply(attempt())));
    expect(h.result.current.attempt).toBeUndefined();
    expect(h.result.current.result).toBeNull();
  });
  it("reconciles an accepted attempt but never resumes unknown; missing GET is not resolution", async () => {
    const a = attempt();
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...unavailable,
      stopAttempt: a,
      queuePaused: true,
    });
    const h = mount();
    await flush();
    expect(h.result.current.canStop).toBe(false);
    await act(async () => h.result.current.resume());
    expect(resumeWindowsStopAttempt).not.toHaveBeenCalled();
    const unknown = attempt({ phase: "uncertain", revision: 2 });
    vi.mocked(reconcileWindowsStopAttempt).mockResolvedValue(reply(unknown));
    await act(async () => h.result.current.reconcile());
    expect(reconcileWindowsStopAttempt).toHaveBeenCalledWith(a);
    vi.mocked(fetchCodexStopEscape).mockResolvedValue(unavailable);
    await act(async () => h.result.current.refresh());
    expect(h.result.current.attempt?.phase).toBe("uncertain");
    expect(h.result.current.canStop).toBe(false);
  });
  it("serial background GET does not starve slow healthy reads; hung read aborts and recovers", async () => {
    const slow = deferred<CodexStopEscapeSnapshot | null>();
    vi.mocked(fetchCodexStopEscape).mockReturnValueOnce(slow.promise);
    const h = mount();
    await act(async () => vi.advanceTimersByTimeAsync(6000));
    expect(fetchCodexStopEscape).toHaveBeenCalledTimes(1);
    await act(async () => slow.resolve(available()));
    expect(h.result.current.canStop).toBe(true);
    const hung = deferred<CodexStopEscapeSnapshot | null>();
    vi.mocked(fetchCodexStopEscape).mockReturnValueOnce(hung.promise);
    await act(async () => vi.advanceTimersByTimeAsync(1500));
    const signal = vi.mocked(fetchCodexStopEscape).mock.calls[1][1];
    expect(signal?.aborted).toBe(false);
    await act(async () => vi.advanceTimersByTimeAsync(10000));
    expect(signal?.aborted).toBe(true);
    await act(async () => vi.advanceTimersByTimeAsync(2500));
    expect(h.result.current.canStop).toBe(true);
  });

  it("observed active turn becoming idle closes old confirmation and never submits", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    const oldConfirm = h.result.current.confirmStop;
    h.rerender({ sid: "s", turn: null });
    expect(h.result.current.confirmation).toBeNull();
    await act(async () => oldConfirm());
    expect(interruptWindowsCodexTurn).not.toHaveBeenCalled();
  });

  it("same evidence later GET may rotate nonce but confirmation sends original exact nonce", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    vi.mocked(fetchCodexStopEscape).mockResolvedValue(available(ticket({ token: "later" })));
    await act(async () => h.result.current.refresh());
    vi.mocked(interruptWindowsCodexTurn).mockResolvedValue(reply(attempt()));
    await act(async () => h.result.current.confirmStop());
    expect(interruptWindowsCodexTurn).toHaveBeenCalledTimes(1);
    expect(interruptWindowsCodexTurn).toHaveBeenCalledWith(
      expect.objectContaining({ token: "nonce1" })
    );
  });

  it("pairingScope and actual confirmed host changes invalidate visible and stale dialog handlers", async () => {
    const h = renderHook(
      ({ device }: { device: string }) => useWindowsCodexStop(true, "s", "h", "t1", device),
      { initialProps: { device: "paired-a" } }
    );
    await flush();
    act(() => h.result.current.openStopConfirmation());
    const oldConfirm = h.result.current.confirmStop;
    h.rerender({ device: "paired-b" });
    expect(h.result.current.confirmation).toBeNull();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    const currentConfirm = h.result.current.confirmStop;
    act(() => rememberConfirmedHostId("different"));
    expect(h.result.current.confirmation).toBeNull();
    await act(async () => {
      await oldConfirm();
      await currentConfirm();
    });
    expect(interruptWindowsCodexTurn).not.toHaveBeenCalled();
    act(() => rememberConfirmedHostId("h"));
    await flush();
    expect(h.result.current.confirmation).toBeNull();
  });

  it("unknown survives unmount and revisit in the same pairing even with empty GET and new ticket", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    vi.mocked(interruptWindowsCodexTurn).mockRejectedValue(new Error("offline"));
    await act(async () => h.result.current.confirmStop());
    h.unmount();
    const revisit = mount();
    await flush();
    expect(revisit.result.current.result).toBe("uncertain");
    expect(revisit.result.current.canStop).toBe(false);
    act(() => revisit.result.current.openStopConfirmation());
    expect(revisit.result.current.confirmation).toBeNull();
    expect(interruptWindowsCodexTurn).toHaveBeenCalledTimes(1);
  });

  it("older revision after authoritative resume cannot resurrect a previous stop or release another pause", async () => {
    const a = attempt({ phase: "terminal_verified", revision: 2, canResume: true });
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...unavailable,
      stopAttempt: a,
      queuePaused: true,
    });
    const h = mount();
    await flush();
    vi.mocked(resumeWindowsStopAttempt).mockResolvedValue(
      reply({ ...a, revision: 3, phase: "resumed", canReconcile: false, canResume: false })
    );
    await act(async () => h.result.current.resume());
    expect(h.result.current.attempt?.phase).toBe("resumed");
    await act(async () => h.result.current.refresh());
    expect(h.result.current.attempt?.revision).toBe(3);
    expect(h.result.current.attempt?.phase).toBe("resumed");
    expect(h.result.current.queuePaused).toBe(true);
    expect(h.result.current.queuePauseKnown).toBe(false);
  });
  it("queue refresh facts stay stable across ticket nonce renewals but change on count or barrier", async () => {
    const h = mount();
    await flush();
    const before = h.result.current.queueFactsKey;
    expect(before).toBe(JSON.stringify([false, null, null]));
    vi.mocked(fetchCodexStopEscape).mockResolvedValue(available(ticket({ token: "rotated" })));
    await act(async () => h.result.current.refresh());
    expect(h.result.current.queueFactsKey).toBe(before);
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({ ...available(), localQueuedCount: 2 });
    await act(async () => h.result.current.refresh());
    expect(h.result.current.queueFactsKey).toBe(JSON.stringify([false, null, 2]));
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...available(),
      localQueuedCount: 2,
      barrierBlocked: true,
    });
    await act(async () => h.result.current.refresh());
    expect(h.result.current.queueFactsKey).toBe(JSON.stringify([false, true, 2]));
  });
  it("stop239 cross-device: missing t1 hold alone is not resume; signed distinct t2 makes it actionable", async () => {
    const a = attempt();
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...unavailable,
      stopAttempt: a,
      queuePaused: true,
    });
    const h = mount();
    await flush();
    expect(h.result.current.attemptFresh).toBe(true);
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({ ...unavailable, queuePaused: false });
    await act(async () => h.result.current.refresh());
    expect(h.result.current.attempt?.phase).toBe("accepted");
    expect(h.result.current.attemptFresh).toBe(false);
    expect(h.result.current.canStop).toBe(false);
    // Distinct current signed t2 proves no dedicated hold existed at issue;
    // manual pause can still exist, and no conclusion about t1 interruption.
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...available(ticket({ turnId: "t2", token: "t2-ticket" })),
      queuePaused: true,
    });
    h.rerender({ sid: "s", turn: "t2" });
    await flush();
    expect(h.result.current.canStop).toBe(true);
    expect(h.result.current.attempt).toBeUndefined();
    expect(h.result.current.previousStopTurnId).toBe("t1");
    expect(h.result.current.queuePaused).toBe(true);
    expect(h.result.current.queuePauseKnown).toBe(true);
    expect(resumeWindowsStopAttempt).not.toHaveBeenCalled();
    act(() => h.result.current.openStopConfirmation());
    vi.mocked(interruptWindowsCodexTurn).mockResolvedValue(
      reply(attempt({ turnId: "t2", attemptId: "a2" }))
    );
    await act(async () => h.result.current.confirmStop());
    expect(interruptWindowsCodexTurn).toHaveBeenCalledTimes(1);
    expect(interruptWindowsCodexTurn).toHaveBeenCalledWith(
      expect.objectContaining({ turnId: "t2", token: "t2-ticket" })
    );
  });

  it.each([
    ["missing", unavailable],
    ["same turn", available(ticket())],
    ["wrong host", available(ticket({ hostId: "other", turnId: "t2" }))],
    ["wrong session", available(ticket({ sessionId: "other", turnId: "t2" }))],
    ["expired", available(ticket({ expiresAtMs: 1, turnId: "t2" }))],
    [
      "not available",
      {
        ...unavailable,
        stopEscape: { ...unavailable.stopEscape, target: ticket({ turnId: "t2" }) },
      },
    ],
  ] as const)(
    "stop239 cross-device: %s cannot retire t1 or enable a stop",
    async (_label, snapshot) => {
      vi.mocked(fetchCodexStopEscape).mockResolvedValue({
        ...unavailable,
        stopAttempt: attempt(),
        queuePaused: true,
      });
      const h = mount();
      await flush();
      vi.mocked(fetchCodexStopEscape).mockResolvedValue(snapshot);
      h.rerender({ sid: "s", turn: null });
      await flush();
      expect(h.result.current.attempt?.turnId).toBe("t1");
      expect(h.result.current.attemptFresh).toBe(false);
      expect(h.result.current.canStop).toBe(false);
      expect(h.result.current.previousStopTurnId).toBeUndefined();
      act(() => h.result.current.openStopConfirmation());
      expect(h.result.current.confirmation).toBeNull();
    }
  );

  it("stop239 signed t2 read superseded by later denial cannot retire t1", async () => {
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({ ...unavailable, stopAttempt: attempt() });
    const h = mount();
    await flush();
    const slow = deferred<CodexStopEscapeSnapshot | null>();
    vi.mocked(fetchCodexStopEscape)
      .mockReturnValueOnce(slow.promise)
      .mockResolvedValue(unavailable);
    h.rerender({ sid: "s", turn: "t2" });
    await flush();
    await act(async () => h.result.current.refresh());
    await act(async () => slow.resolve(available(ticket({ turnId: "t2" }))));
    expect(h.result.current.canStop).toBe(false);
    expect(h.result.current.attempt?.turnId).toBe("t1");
    expect(h.result.current.previousStopTurnId).toBeUndefined();
  });

  it("stop239 lost t1 response stays unknown until distinct signed t2; retired t1 cannot reopen", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    vi.mocked(interruptWindowsCodexTurn).mockRejectedValue(new Error("offline"));
    await act(async () => h.result.current.confirmStop());
    vi.mocked(fetchCodexStopEscape).mockResolvedValue(unavailable);
    await act(async () => h.result.current.refresh());
    expect(h.result.current.result).toBe("uncertain");
    vi.mocked(fetchCodexStopEscape).mockResolvedValue(available(ticket({ turnId: "t2" })));
    h.rerender({ sid: "s", turn: "t2" });
    await flush();
    expect(h.result.current.result).toBeNull();
    expect(h.result.current.previousStopTurnId).toBe("t1");
    expect(h.result.current.canStop).toBe(true);
    vi.mocked(fetchCodexStopEscape).mockResolvedValue(available(ticket()));
    h.rerender({ sid: "s", turn: null });
    await flush();
    expect(h.result.current.canStop).toBe(false);
    expect(interruptWindowsCodexTurn).toHaveBeenCalledTimes(1);
  });

  it("stop239 exact resumed receipt is historical fact even after an empty GET", async () => {
    const a = attempt({ phase: "terminal_verified", canResume: true });
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...unavailable,
      stopAttempt: a,
      queuePaused: true,
    });
    const h = mount();
    await flush();
    vi.mocked(resumeWindowsStopAttempt).mockResolvedValue(
      reply({ ...a, phase: "resumed", revision: 2, canReconcile: false, canResume: false })
    );
    await act(async () => h.result.current.resume());
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({ ...unavailable, queuePaused: true });
    await act(async () => h.result.current.refresh());
    expect(h.result.current.attempt?.phase).toBe("resumed");
    expect(h.result.current.attemptFresh).toBe(true);
    expect(h.result.current.result).toBeNull();
  });

  it("stop239 in-flight t1 cannot permit t2 until it returns and another exact read; late t1 proof only history", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    const pending = deferred<InterruptTurnResult>();
    vi.mocked(interruptWindowsCodexTurn).mockReturnValue(pending.promise);
    act(() => {
      void h.result.current.confirmStop();
    });
    vi.mocked(fetchCodexStopEscape).mockResolvedValue(available(ticket({ turnId: "t2" })));
    h.rerender({ sid: "s", turn: "t2" });
    await flush();
    expect(h.result.current.stopping).toBe(true);
    expect(h.result.current.canStop).toBe(false);
    await act(async () =>
      pending.resolve(reply(attempt({ phase: "terminal_verified", canResume: true })))
    );
    expect(h.result.current.stopping).toBe(false);
    expect(h.result.current.attempt?.turnId).toBe("t1");
    expect(h.result.current.attemptFresh).toBe(false);
    expect(h.result.current.attempt?.canResume).toBe(false);
    expect(h.result.current.canStop).toBe(false);
    await act(async () => h.result.current.refresh());
    expect(h.result.current.canStop).toBe(true);
    expect(h.result.current.previousStopTurnId).toBe("t1");
    expect(interruptWindowsCodexTurn).toHaveBeenCalledTimes(1);
    expect(resumeWindowsStopAttempt).not.toHaveBeenCalled();
  });

  it("stop239 canonical newer B2 attempt wins over t1 receipt arriving later", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    const pending = deferred<InterruptTurnResult>();
    vi.mocked(interruptWindowsCodexTurn).mockReturnValue(pending.promise);
    act(() => {
      void h.result.current.confirmStop();
    });
    const b2 = attempt({ turnId: "t2", attemptId: "B2", phase: "uncertain", revision: 7 });
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...unavailable,
      stopAttempt: b2,
      queuePaused: true,
    });
    h.rerender({ sid: "s", turn: "t2" });
    await flush();
    expect(h.result.current.attempt?.attemptId).toBe("B2");
    await act(async () =>
      pending.resolve(
        reply(attempt({ attemptId: "A1", phase: "terminal_verified", canResume: true }))
      )
    );
    expect(h.result.current.attempt?.attemptId).toBe("B2");
    expect(h.result.current.attempt?.phase).toBe("uncertain");
    expect(h.result.current.canStop).toBe(false);
    expect(h.result.current.attempt?.canResume).toBe(false);
    await act(async () => h.result.current.resume());
    expect(resumeWindowsStopAttempt).not.toHaveBeenCalled();
  });

  it("stop239 unknown same-turn requires requested read-reference echo and fresh different nonce", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    vi.mocked(interruptWindowsCodexTurn).mockRejectedValue(new Error("offline"));
    await act(async () => h.result.current.confirmStop());
    const replacement = ticket({ token: "fresh", readReference: "b".repeat(64) });
    vi.mocked(fetchCodexStopEscape).mockResolvedValue(available(replacement));
    await act(async () => h.result.current.refresh());
    expect(fetchCodexStopEscape).toHaveBeenLastCalledWith(
      "s",
      expect.any(AbortSignal),
      "a".repeat(64),
      { hostId: "h", turnId: "t1" }
    );
    expect(h.result.current.canStop).toBe(false);
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...available(replacement),
      previousStopTargetNoLongerAdmissible: "c".repeat(64),
    });
    await act(async () => h.result.current.refresh());
    expect(h.result.current.canStop).toBe(false);
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...available(ticket()),
      previousStopTargetNoLongerAdmissible: "a".repeat(64),
    });
    await act(async () => h.result.current.refresh());
    expect(h.result.current.canStop).toBe(false);
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...available(replacement),
      previousStopTargetNoLongerAdmissible: "a".repeat(64),
    });
    await act(async () => h.result.current.refresh());
    expect(h.result.current.canStop).toBe(true);
    expect(h.result.current.result).toBeNull();
    expect(interruptWindowsCodexTurn).toHaveBeenCalledTimes(1);
    act(() => h.result.current.openStopConfirmation());
    expect(h.result.current.confirmation?.token).toBe("fresh");
    vi.mocked(interruptWindowsCodexTurn).mockResolvedValue(reply(attempt()));
    await act(async () => h.result.current.confirmStop());
    expect(interruptWindowsCodexTurn).toHaveBeenCalledTimes(2);
    expect(interruptWindowsCodexTurn).toHaveBeenLastCalledWith(
      expect.objectContaining({ token: "fresh" })
    );
  });

  it("stop239 pending marker survives in-tab reload without raw write nonce; old waiter budget still blocks", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    const pending = deferred<InterruptTurnResult>();
    vi.mocked(interruptWindowsCodexTurn).mockReturnValue(pending.promise);
    act(() => {
      void h.result.current.confirmStop();
    });
    const storage = Object.keys(sessionStorage)
      .map((key) => sessionStorage.getItem(key))
      .join("\n");
    expect(storage).toContain("a".repeat(64));
    expect(storage).not.toContain("nonce1");
    h.unmount();
    // Clear only module memory via new pairing epoch, preserving actual
    // authenticated stable pairingScope and tab sessionStorage.
    advancePairingEpoch();
    const replacement = ticket({ token: "fresh", readReference: "b".repeat(64) });
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...available(replacement),
      previousStopTargetNoLongerAdmissible: "a".repeat(64),
    });
    const revisit = mount();
    await flush();
    expect(revisit.result.current.result).toBe("uncertain");
    expect(revisit.result.current.canStop).toBe(false);
    expect(fetchCodexStopEscape).toHaveBeenLastCalledWith("s", expect.any(AbortSignal), undefined);
    await act(async () => vi.advanceTimersByTimeAsync(30000));
    vi.mocked(fetchCodexStopEscape).mockImplementation(async () => ({
      ...available(ticket({ token: "fresh", readReference: "b".repeat(64) })),
      previousStopTargetNoLongerAdmissible: "a".repeat(64),
    }));
    await act(async () => revisit.result.current.refresh());
    expect(revisit.result.current.canStop).toBe(true);
    expect(interruptWindowsCodexTurn).toHaveBeenCalledTimes(1);
  });

  it("stop239 no stable pairing scope or read-reference, and failed durable guard, deny confirmation writes", async () => {
    const unbound = renderHook(() => useWindowsCodexStop(true, "s", "h", "t1"));
    await flush();
    expect(unbound.result.current.canStop).toBe(false);
    unbound.unmount();
    vi.mocked(fetchCodexStopEscape).mockResolvedValue(
      available(ticket({ readReference: undefined }))
    );
    const h = mount();
    await flush();
    expect(h.result.current.canStop).toBe(false);
    vi.mocked(fetchCodexStopEscape).mockResolvedValue(available());
    await act(async () => h.result.current.refresh());
    act(() => h.result.current.openStopConfirmation());
    const write = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("storage disabled");
    });
    try {
      await act(async () => h.result.current.confirmStop());
      expect(interruptWindowsCodexTurn).not.toHaveBeenCalled();
      expect(h.result.current.canStop).toBe(false);
    } finally {
      write.mockRestore();
    }
  });
  it("stop239 newer caller denial closes frozen dialog; earlier caller denial can't erase newer dedicated GET", async () => {
    const oldCallerOrder = beginWindowsStopObservation();
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    act(() => h.result.current.observeCallerStop(oldCallerOrder, unavailable.stopEscape));
    expect(h.result.current.confirmation).not.toBeNull();
    const newerCallerOrder = beginWindowsStopObservation();
    act(() => h.result.current.observeCallerStop(newerCallerOrder, unavailable.stopEscape));
    expect(h.result.current.confirmation).toBeNull();
    expect(h.result.current.canStop).toBe(false);
    await act(async () => h.result.current.confirmStop());
    expect(interruptWindowsCodexTurn).not.toHaveBeenCalled();
  });

  it("stop239 newer caller negative fences old in-flight dedicated response; no positive rights from caller", async () => {
    const old = deferred<CodexStopEscapeSnapshot | null>();
    vi.mocked(fetchCodexStopEscape).mockReturnValueOnce(old.promise);
    const h = mount();
    await flush();
    act(() =>
      h.result.current.observeCallerStop(beginWindowsStopObservation(), unavailable.stopEscape)
    );
    await act(async () => old.resolve(available()));
    expect(h.result.current.canStop).toBe(false);
    act(() =>
      h.result.current.observeCallerStop(beginWindowsStopObservation(), available().stopEscape)
    );
    expect(h.result.current.canStop).toBe(false);
    await act(async () => h.result.current.refresh());
    expect(h.result.current.canStop).toBe(true);
  });
  it("stop239 caller B2 hint can block t1 receipt but cannot remove pending guard without dedicated read", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    const pending = deferred<InterruptTurnResult>();
    vi.mocked(interruptWindowsCodexTurn).mockReturnValue(pending.promise);
    act(() => {
      void h.result.current.confirmStop();
    });
    act(() =>
      h.result.current.observeCallerStop(
        beginWindowsStopObservation(),
        unavailable.stopEscape,
        attempt({ turnId: "t2", attemptId: "caller-B2", phase: "uncertain" })
      )
    );
    await act(async () => pending.resolve(reply(attempt({ attemptId: "A1" }))));
    expect(h.result.current.attempt?.attemptId).toBe("caller-B2");
    expect(h.result.current.attemptFresh).toBe(false);
    expect(h.result.current.result).toBe("uncertain");
    expect(
      Object.keys(sessionStorage)
        .map((k) => sessionStorage.getItem(k))
        .join("")
    ).toContain("a".repeat(64));
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...unavailable,
      stopAttempt: attempt({ turnId: "t2", attemptId: "caller-B2", phase: "uncertain" }),
    });
    await act(async () => h.result.current.refresh());
    expect(h.result.current.attempt?.attemptId).toBe("caller-B2");
    expect(h.result.current.attemptFresh).toBe(true);
    expect(h.result.current.result).toBeNull();
    expect(
      Object.keys(sessionStorage)
        .map((k) => sessionStorage.getItem(k))
        .join("")
    ).not.toContain("a".repeat(64));
  });
  it.each(["not_sent", "lost_receipt"] as const)(
    "stop239 transient claimed same-turn recovery (%s) uses original read reference",
    async (mode) => {
      const h = mount();
      await flush();
      act(() => h.result.current.openStopConfirmation());
      let finish!: (r: InterruptTurnResult) => void;
      let fail!: (e: Error) => void;
      vi.mocked(interruptWindowsCodexTurn).mockReturnValue(
        new Promise((resolve, reject) => {
          finish = resolve;
          fail = reject;
        })
      );
      act(() => {
        void h.result.current.confirmStop();
      });
      vi.mocked(fetchCodexStopEscape).mockResolvedValue({
        ...unavailable,
        stopAttempt: attempt({ phase: "claimed", dispatchDone: false }),
        queuePaused: true,
      });
      await act(async () => h.result.current.refresh());
      expect(h.result.current.canStop).toBe(false);
      await act(async () => {
        if (mode === "not_sent")
          finish({
            ok: false,
            uncertain: false,
            reasonCode: "stop_not_sent",
            delivery: "not_sent",
            expectedTurnId: null,
            interruptedTurnId: null,
          });
        else fail(new Error("offline"));
      });
      const replacement = ticket({ token: "fresh-after-release", readReference: "b".repeat(64) });
      vi.mocked(fetchCodexStopEscape).mockResolvedValue(available(replacement));
      await act(async () => h.result.current.refresh());
      expect(fetchCodexStopEscape).toHaveBeenLastCalledWith(
        "s",
        expect.any(AbortSignal),
        "a".repeat(64),
        { hostId: "h", turnId: "t1" }
      );
      if (mode === "lost_receipt") expect(h.result.current.canStop).toBe(false);
      vi.mocked(fetchCodexStopEscape).mockImplementation(async (_sid, _signal, previous) => ({
        ...available(replacement),
        ...(previous === "a".repeat(64) ? { previousStopTargetNoLongerAdmissible: previous } : {}),
      }));
      await act(async () => h.result.current.refresh());
      expect(h.result.current.canStop).toBe(true);
      expect(h.result.current.attempt).toBeUndefined();
      expect(interruptWindowsCodexTurn).toHaveBeenCalledTimes(1);
    }
  );

  it("stop239 transient claimed observation retains old read reference in storage through reload", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    const pending = deferred<InterruptTurnResult>();
    vi.mocked(interruptWindowsCodexTurn).mockReturnValue(pending.promise);
    act(() => {
      void h.result.current.confirmStop();
    });
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...unavailable,
      stopAttempt: attempt({ phase: "claimed", dispatchDone: false }),
      queuePaused: true,
    });
    await act(async () => h.result.current.refresh());
    expect(
      Object.keys(sessionStorage)
        .map((k) => sessionStorage.getItem(k))
        .join("")
    ).toContain("a".repeat(64));
    h.unmount();
    advancePairingEpoch();
    vi.mocked(fetchCodexStopEscape).mockImplementation(async () =>
      available(ticket({ token: "fresh", readReference: "b".repeat(64) }))
    );
    const revisit = mount();
    await flush();
    expect(revisit.result.current.canStop).toBe(false);
    await act(async () => vi.advanceTimersByTimeAsync(30000));
    vi.mocked(fetchCodexStopEscape).mockImplementation(async (_sid, _signal, ref) => ({
      ...available(ticket({ token: "fresh", readReference: "b".repeat(64) })),
      ...(ref === "a".repeat(64) ? { previousStopTargetNoLongerAdmissible: ref } : {}),
    }));
    await act(async () => revisit.result.current.refresh());
    expect(revisit.result.current.canStop).toBe(true);
    expect(interruptWindowsCodexTurn).toHaveBeenCalledTimes(1);
  });

  it.each(["claimed", "accepted", "uncertain", "terminal_verified", "interrupted"] as const)(
    "stop239 read-only observed %s same turn only temporary claim can retire on fresh signature",
    async (phase) => {
      vi.mocked(fetchCodexStopEscape).mockResolvedValue({
        ...unavailable,
        stopAttempt: attempt({ phase, dispatchDone: phase !== "claimed" }),
        queuePaused: true,
      });
      const h = mount();
      await flush();
      vi.mocked(fetchCodexStopEscape).mockResolvedValue(
        available(ticket({ token: "fresh", readReference: "b".repeat(64) }))
      );
      await act(async () => h.result.current.refresh());
      expect(h.result.current.canStop).toBe(phase === "claimed");
      expect(h.result.current.attempt?.phase).toBe(phase === "claimed" ? undefined : phase);
      expect(interruptWindowsCodexTurn).not.toHaveBeenCalled();
    }
  );

  it("stop239 explicit own zero cannot remove a newer durable record", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    const pending = deferred<InterruptTurnResult>();
    vi.mocked(interruptWindowsCodexTurn).mockReturnValue(pending.promise);
    act(() => {
      void h.result.current.confirmStop();
    });
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...unavailable,
      stopAttempt: attempt({ phase: "claimed", dispatchDone: false }),
      queuePaused: true,
    });
    await act(async () => h.result.current.refresh());
    const newer = attempt({ attemptId: "B", revision: 4, phase: "accepted" });
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...unavailable,
      stopAttempt: newer,
      queuePaused: true,
    });
    await act(async () => h.result.current.refresh());
    await act(async () =>
      pending.resolve({
        ok: false,
        uncertain: false,
        reasonCode: "stop_not_sent",
        delivery: "not_sent",
        expectedTurnId: null,
        interruptedTurnId: null,
      })
    );
    expect(h.result.current.attempt?.attemptId).toBe("B");
    expect(h.result.current.canStop).toBe(false);
  });
  it("stop239 old reference cannot directly retire a newer exact claimed revision", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    let fail!: (e: Error) => void;
    vi.mocked(interruptWindowsCodexTurn).mockReturnValue(
      new Promise((_resolve, reject) => {
        fail = reject;
      })
    );
    act(() => {
      void h.result.current.confirmStop();
    });
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...unavailable,
      stopAttempt: attempt({ phase: "claimed", dispatchDone: false, revision: 1 }),
      queuePaused: true,
    });
    await act(async () => h.result.current.refresh());
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...unavailable,
      stopAttempt: attempt({ phase: "claimed", dispatchDone: false, revision: 2 }),
      queuePaused: true,
    });
    await act(async () => h.result.current.refresh());
    await act(async () => fail(new Error("offline")));
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...available(ticket({ token: "new-1", readReference: "b".repeat(64) })),
      previousStopTargetNoLongerAdmissible: "a".repeat(64),
    });
    await act(async () => h.result.current.refresh());
    expect(h.result.current.attempt?.revision).toBe(2);
    expect(h.result.current.canStop).toBe(false);
    // A later independent positive, no-local-pending read may retire that
    // separate transient observation; the older ticket witness didn't.
    vi.mocked(fetchCodexStopEscape).mockResolvedValue(
      available(ticket({ token: "new-2", readReference: "c".repeat(64) }))
    );
    await act(async () => h.result.current.refresh());
    expect(h.result.current.attempt).toBeUndefined();
    expect(h.result.current.canStop).toBe(true);
    expect(interruptWindowsCodexTurn).toHaveBeenCalledTimes(1);
  });
  it("stop239 same-turn reconnect/route change needs old-ref proof and fresh manual confirmation", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    vi.mocked(interruptWindowsCodexTurn).mockRejectedValue(new Error("offline"));
    await act(async () => h.result.current.confirmStop());
    const replacement = ticket({
      channel: "narrow_ui_stop",
      generationDigest: "new-generation",
      token: "fresh-route",
      readReference: "b".repeat(64),
    });
    vi.mocked(fetchCodexStopEscape).mockResolvedValue(available(replacement));
    await act(async () => h.result.current.refresh());
    expect(h.result.current.result).toBe("uncertain");
    expect(h.result.current.canStop).toBe(false);
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...available({ ...replacement, hostId: "foreign" }),
      previousStopTargetNoLongerAdmissible: "a".repeat(64),
    });
    await act(async () => h.result.current.refresh());
    expect(h.result.current.canStop).toBe(false);
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...available(replacement),
      previousStopTargetNoLongerAdmissible: "c".repeat(64),
    });
    await act(async () => h.result.current.refresh());
    expect(h.result.current.canStop).toBe(false);
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...available(replacement),
      previousStopTargetNoLongerAdmissible: "a".repeat(64),
    });
    await act(async () => h.result.current.refresh());
    expect(fetchCodexStopEscape).toHaveBeenLastCalledWith(
      "s",
      expect.any(AbortSignal),
      "a".repeat(64),
      { hostId: "h", turnId: "t1" }
    );
    expect(h.result.current.canStop).toBe(true);
    expect(interruptWindowsCodexTurn).toHaveBeenCalledTimes(1);
    act(() => h.result.current.openStopConfirmation());
    expect(h.result.current.confirmation).toEqual(replacement);
    vi.mocked(interruptWindowsCodexTurn).mockResolvedValue(
      reply(attempt({ channel: "narrow_ui_stop" }))
    );
    await act(async () => h.result.current.confirmStop());
    expect(interruptWindowsCodexTurn).toHaveBeenCalledTimes(2);
    expect(interruptWindowsCodexTurn).toHaveBeenLastCalledWith(replacement);
  });

  it("stop239 reload marker's old reference survives disconnect and proves new generation/route", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    const p = deferred<InterruptTurnResult>();
    vi.mocked(interruptWindowsCodexTurn).mockReturnValue(p.promise);
    act(() => {
      void h.result.current.confirmStop();
    });
    h.unmount();
    advancePairingEpoch();
    vi.mocked(fetchCodexStopEscape).mockImplementation(async (_sid, _signal, ref) => ({
      ...available(
        ticket({
          channel: "narrow_ui_stop",
          generationDigest: "g2",
          token: "new",
          readReference: "b".repeat(64),
        })
      ),
      ...(ref === "a".repeat(64) ? { previousStopTargetNoLongerAdmissible: ref } : {}),
    }));
    const revisit = mount();
    await flush();
    expect(revisit.result.current.canStop).toBe(false);
    expect(revisit.result.current.result).toBe("uncertain");
    await act(async () => vi.advanceTimersByTimeAsync(30000));
    await act(async () => revisit.result.current.refresh());
    expect(revisit.result.current.canStop).toBe(true);
    expect(interruptWindowsCodexTurn).toHaveBeenCalledTimes(1);
  });

  it("stop239 stale popup closes on new connection evidence before click, even same round and valid readRef", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    const oldConfirm = h.result.current.confirmStop;
    const replacement = ticket({
      channel: "narrow_ui_stop",
      generationDigest: "new-g",
      token: "new-token",
      readReference: "b".repeat(64),
    });
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...available(replacement),
      previousStopTargetNoLongerAdmissible: "a".repeat(64),
    });
    await act(async () => h.result.current.refresh());
    expect(h.result.current.confirmation).toBeNull();
    await act(async () => oldConfirm());
    expect(interruptWindowsCodexTurn).not.toHaveBeenCalled();
    act(() => h.result.current.openStopConfirmation());
    expect(h.result.current.confirmation).toEqual(replacement);
    vi.mocked(interruptWindowsCodexTurn).mockResolvedValue(
      reply(attempt({ channel: "narrow_ui_stop" }))
    );
    await act(async () => h.result.current.confirmStop());
    expect(interruptWindowsCodexTurn).toHaveBeenCalledTimes(1);
    expect(interruptWindowsCodexTurn).toHaveBeenLastCalledWith(replacement);
  });

  it("stop239 reconnect witness cannot discard an actual accepted hold", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    vi.mocked(interruptWindowsCodexTurn).mockRejectedValue(new Error("offline"));
    await act(async () => h.result.current.confirmStop());
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...unavailable,
      stopAttempt: attempt({ phase: "accepted" }),
      queuePaused: true,
    });
    await act(async () => h.result.current.refresh());
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...available(
        ticket({
          channel: "narrow_ui_stop",
          generationDigest: "new-g",
          token: "new-token",
          readReference: "b".repeat(64),
        })
      ),
      previousStopTargetNoLongerAdmissible: "a".repeat(64),
    });
    await act(async () => h.result.current.refresh());
    expect(h.result.current.attempt?.phase).toBe("accepted");
    expect(h.result.current.canStop).toBe(false);
  });

  it("stop239 definitive own zero plus signed reconnect can retire only old transient claim", async () => {
    const h = mount();
    await flush();
    act(() => h.result.current.openStopConfirmation());
    const pending = deferred<InterruptTurnResult>();
    vi.mocked(interruptWindowsCodexTurn).mockReturnValue(pending.promise);
    act(() => {
      void h.result.current.confirmStop();
    });
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...unavailable,
      stopAttempt: attempt({ phase: "claimed", dispatchDone: false }),
      queuePaused: true,
    });
    await act(async () => h.result.current.refresh());
    await act(async () =>
      pending.resolve({
        ok: false,
        uncertain: false,
        reasonCode: "stop_not_sent",
        delivery: "not_sent",
        interruptedTurnId: null,
        expectedTurnId: null,
      })
    );
    const replacement = ticket({
      channel: "narrow_ui_stop",
      generationDigest: "reconnected",
      token: "new",
      readReference: "b".repeat(64),
    });
    vi.mocked(fetchCodexStopEscape).mockResolvedValue(available(replacement));
    await act(async () => h.result.current.refresh());
    expect(h.result.current.result).toBe("not_sent");
    expect(h.result.current.attempt).toBeUndefined();
    expect(h.result.current.canStop).toBe(true);
    expect(interruptWindowsCodexTurn).toHaveBeenCalledTimes(1);
  });
  it("stop239 exact not-applied Resume receipt never releases hold; later dedicated GET permits manual retry", async () => {
    const a = attempt({ phase: "terminal_verified", revision: 3, canResume: true });
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...unavailable,
      stopAttempt: a,
      queuePaused: true,
    });
    const h = mount();
    await flush();
    const pending = deferred<InterruptTurnResult>();
    vi.mocked(resumeWindowsStopAttempt).mockReturnValue(pending.promise);
    act(() => {
      void h.result.current.resume();
    });
    // A pre-receipt GET at the exact same revision isn't permission to retry.
    await act(async () => h.result.current.refresh());
    const resumeReference = {
      hostId: a.hostId,
      sessionId: a.sessionId,
      turnId: a.turnId,
      attemptId: a.attemptId,
      revision: a.revision,
    };
    await act(async () =>
      pending.resolve({
        ok: false,
        uncertain: false,
        expectedTurnId: null,
        interruptedTurnId: null,
        reasonCode: "stop_target_unverified",
        resumeDelivery: "not_applied",
        resumeReference,
      })
    );
    expect(h.result.current.result).toBeNull();
    expect(h.result.current.resumeNotApplied).toBe(true);
    expect(h.result.current.attempt?.revision).toBe(3);
    expect(h.result.current.attempt?.phase).toBe("terminal_verified");
    expect(h.result.current.attemptFresh).toBe(false);
    expect(h.result.current.attempt?.canResume).toBe(false);
    expect(h.result.current.queuePaused).toBe(true);
    await act(async () => h.result.current.resume());
    expect(resumeWindowsStopAttempt).toHaveBeenCalledTimes(1);
    await act(async () => h.result.current.refresh());
    expect(h.result.current.resumeNotApplied).toBe(true);
    expect(h.result.current.attempt?.canResume).toBe(true);
    expect(h.result.current.queuePaused).toBe(true);
    vi.mocked(resumeWindowsStopAttempt).mockResolvedValue(
      reply({ ...a, phase: "resumed", revision: 4, canResume: false, canReconcile: false })
    );
    await act(async () => h.result.current.resume());
    expect(resumeWindowsStopAttempt).toHaveBeenCalledTimes(2);
    expect(resumeWindowsStopAttempt).toHaveBeenLastCalledWith(a);
    expect(h.result.current.resumeNotApplied).not.toBe(true);
    expect(h.result.current.attempt?.phase).toBe("resumed");
  });

  it.each([
    { resumeDelivery: undefined },
    { resumeReference: undefined },
    {
      resumeReference: {
        hostId: "wrong",
        sessionId: "s",
        turnId: "t1",
        attemptId: "a",
        revision: 3,
      },
    },
    {
      resumeReference: {
        hostId: "h",
        sessionId: "wrong",
        turnId: "t1",
        attemptId: "a",
        revision: 3,
      },
    },
    {
      resumeReference: {
        hostId: "h",
        sessionId: "s",
        turnId: "other",
        attemptId: "a",
        revision: 3,
      },
    },
    { resumeReference: { hostId: "h", sessionId: "s", turnId: "t1", attemptId: "B", revision: 3 } },
    { resumeReference: { hostId: "h", sessionId: "s", turnId: "t1", attemptId: "a", revision: 4 } },
    { ok: true },
    { uncertain: true },
  ])(
    "stop239 malformed/unscoped Resume rejection %# retains unknown after same revision GET",
    async (over) => {
      const a = attempt({ phase: "terminal_verified", revision: 3, canResume: true });
      vi.mocked(fetchCodexStopEscape).mockResolvedValue({
        ...unavailable,
        stopAttempt: a,
        queuePaused: true,
      });
      const h = mount();
      await flush();
      const resumeReference = {
        hostId: "h",
        sessionId: "s",
        turnId: "t1",
        attemptId: "a",
        revision: 3,
      };
      vi.mocked(resumeWindowsStopAttempt).mockResolvedValue({
        ok: false,
        uncertain: false,
        expectedTurnId: null,
        interruptedTurnId: null,
        reasonCode: "stop_target_unverified",
        resumeDelivery: "not_applied",
        resumeReference,
        ...over,
      } as InterruptTurnResult);
      await act(async () => h.result.current.resume());
      await act(async () => h.result.current.refresh());
      expect(h.result.current.result).toBe("uncertain");
      expect(h.result.current.resumeNotApplied).not.toBe(true);
      expect(h.result.current.attempt?.canResume).toBe(false);
      await act(async () => h.result.current.resume());
      expect(resumeWindowsStopAttempt).toHaveBeenCalledTimes(1);
    }
  );

  it("stop239 late scoped not-applied receipt cannot regress a newer verified revision", async () => {
    const a = attempt({ phase: "terminal_verified", revision: 3, canResume: true });
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...unavailable,
      stopAttempt: a,
      queuePaused: true,
    });
    const h = mount();
    await flush();
    const pending = deferred<InterruptTurnResult>();
    vi.mocked(resumeWindowsStopAttempt).mockReturnValue(pending.promise);
    act(() => {
      void h.result.current.resume();
    });
    const newer = attempt({ phase: "interrupted", revision: 4, canResume: true });
    vi.mocked(fetchCodexStopEscape).mockResolvedValue({
      ...unavailable,
      stopAttempt: newer,
      queuePaused: true,
    });
    await act(async () => h.result.current.refresh());
    await act(async () =>
      pending.resolve({
        ok: false,
        uncertain: false,
        expectedTurnId: null,
        interruptedTurnId: null,
        resumeDelivery: "not_applied",
        resumeReference: { hostId: "h", sessionId: "s", turnId: "t1", attemptId: "a", revision: 3 },
      })
    );
    expect(h.result.current.attempt?.revision).toBe(4);
    expect(h.result.current.attempt?.phase).toBe("interrupted");
    expect(h.result.current.resumeNotApplied).not.toBe(true);
    expect(resumeWindowsStopAttempt).toHaveBeenCalledTimes(1);
  });
});
