import { afterEach, describe, expect, it, vi } from "vitest";
import {
  fetchCodexStopEscape,
  interruptWindowsCodexTurn,
  reconcileWindowsStopAttempt,
  resumeWindowsStopAttempt,
} from "@/mobile/codexIpcApi";

const target = {
  hostId: "h",
  sessionId: "session",
  turnId: "turn",
  channel: "desktop_ipc" as const,
  generationDigest: "digest",
  token: "issued-token",
  readReference: "a".repeat(64),
  expiresAtMs: 15000,
};
const attempt = {
  hostId: "h",
  sessionId: "session",
  turnId: "turn",
  attemptId: "attempt",
  channel: "desktop_ipc" as const,
  phase: "terminal_verified" as const,
  revision: 4,
  dispatchDone: true,
  reasonCode: "stop_terminal_verified",
  canReconcile: false,
  canResume: true,
};
function server(body: unknown, status = 200) {
  const f = vi.fn(async (_url: string, _opts?: RequestInit) => Response.json(body, { status }));
  vi.stubGlobal("fetch", f);
  return f;
}
afterEach(() => vi.unstubAllGlobals());
describe("stop239 caller-scoped wire contract", () => {
  it("carries scoped recovery only in private GET headers and accepts an exact no-ticket idle witness", async () => {
    const recovery = { hostId: "h", turnId: "turn" };
    const proof = { ...recovery, sessionId: "session", readReference: target.readReference };
    const idle = {
      stopEscape: { available: false, channel: "none", requiresAxPermission: false },
      pastStopGuard: proof,
    };
    const request = () =>
      fetchCodexStopEscape("session", undefined, target.readReference, recovery);
    const f = server(idle);
    expect((await request())?.pastStopGuard).toEqual(proof);
    expect(new Headers(f.mock.calls[0][1]?.headers).get("X-Tuvis-Stop-Recovery")).toBe(
      JSON.stringify(recovery)
    );
    expect(f.mock.calls[0][0]).not.toContain("turn");
    server({ ...idle, pastStopGuard: { ...proof, hostId: "other" } });
    expect((await request())?.pastStopGuard).toBeUndefined();
    server({ ...idle, stopAttempt: attempt });
    expect((await request())?.pastStopGuard).toBeUndefined();
  });
  it("keeps a damaged guard check read-only, caller scoped and out of the URL", async () => {
    const checkId = "r:" + "c".repeat(32);
    const denied = { available: false, channel: "none", requiresAxPermission: false };
    const f = server({ stopEscape: denied, damagedCheckId: checkId });
    const first = { hostId: "h", damaged: true as const };
    expect(
      (await fetchCodexStopEscape("session", undefined, undefined, first))?.damagedCheckId
    ).toBe(checkId);
    await fetchCodexStopEscape("session", undefined, undefined, { ...first, checkId });
    expect(f.mock.calls[1][0]).not.toContain(checkId);
    expect(new Headers(f.mock.calls[1][1]?.headers).get("X-Tuvis-Stop-Recovery")).toBe(
      JSON.stringify({ ...first, checkId })
    );
    expect((await fetchCodexStopEscape("session"))?.damagedCheckId).toBeUndefined();
    server({ stopEscape: denied, clearDamagedGuard: { hostId: "other", sessionId: "session" } });
    expect(
      (await fetchCodexStopEscape("session", undefined, undefined, first))?.clearDamagedGuard
    ).toBeUndefined();
  });

  it("returns the sibling attempt independently of the queue's earliest pause", async () => {
    server({
      stopEscape: { available: false, channel: "none", requiresAxPermission: false },
      stopAttempt: attempt,
      queuePaused: true,
    });
    expect((await fetchCodexStopEscape("session"))?.stopAttempt).toEqual(attempt);
  });
  it("rejects a malformed hold even when an otherwise valid target is present", async () => {
    server({
      stopEscape: { available: true, channel: "desktop_ipc", requiresAxPermission: false, target },
      stopAttempt: { ...attempt, revision: 0 },
    });
    expect(await fetchCodexStopEscape("session")).toBeNull();
  });
  it("rejects a read for another session and contradictory attempt/target host identities", async () => {
    const stopEscape = {
      available: true,
      channel: "desktop_ipc",
      requiresAxPermission: false,
      target,
    };
    server({ stopEscape, stopAttempt: { ...attempt, hostId: "other" } });
    expect(await fetchCodexStopEscape("session")).toBeNull();
    server({ stopEscape });
    expect(await fetchCodexStopEscape("another-session")).toBeNull();
  });
  it("only carries a scoped recovery witness for the requested old nonce and a distinct newly issued target; never puts the nonce in URLs", async () => {
    const old = "b".repeat(64);
    const ready = {
      stopEscape: { available: true, channel: "desktop_ipc", requiresAxPermission: false, target },
      previousStopTargetNoLongerAdmissible: old,
    };
    const f = server(ready);
    expect((await fetchCodexStopEscape("session"))?.stopEscape.target?.readReference).toBe(
      target.readReference
    );
    f.mockClear();
    expect(
      (await fetchCodexStopEscape("session", undefined, old))?.previousStopTargetNoLongerAdmissible
    ).toBe(old);
    expect(f.mock.calls[0][0]).toBe("/m/api/v1/codex/stop-escape?sessionId=session");
    expect(new Headers(f.mock.calls[0][1]?.headers).get("X-Tuvis-Previous-Stop-Target")).toBe(old);
    expect(
      (await fetchCodexStopEscape("session"))?.previousStopTargetNoLongerAdmissible
    ).toBeUndefined();
    expect(
      (await fetchCodexStopEscape("session", undefined, "c".repeat(64)))
        ?.previousStopTargetNoLongerAdmissible
    ).toBeUndefined();
    server({
      ...ready,
      stopEscape: { available: false, channel: "none", requiresAxPermission: false },
    });
    expect(
      (await fetchCodexStopEscape("session", undefined, old))?.previousStopTargetNoLongerAdmissible
    ).toBeUndefined();
  });
  it("a Stop bearer token is not sent in the recovery header and a malformed read reference cannot look like an issued one", async () => {
    const stopEscape = {
      available: true,
      channel: "desktop_ipc",
      requiresAxPermission: false,
      target,
    };
    const f = server({ stopEscape });
    await fetchCodexStopEscape("session", undefined, target.token);
    expect(new Headers(f.mock.calls[0][1]?.headers).get("X-Tuvis-Previous-Stop-Target")).toBeNull();
    server({ stopEscape: { ...stopEscape, target: { ...target, readReference: target.token } } });
    expect(await fetchCodexStopEscape("session")).toBeNull();
  });
  it("sends the issued token and host, never the projection or a guessed menu command", async () => {
    const f = server({ ok: true, stopAttempt: attempt, queuePaused: true });
    expect((await interruptWindowsCodexTurn(target)).stopAttempt).toEqual(attempt);
    expect(f.mock.calls[0][0]).toBe("/m/api/v1/codex/turn/interrupt");
    expect(JSON.parse(String(f.mock.calls[0][1]?.body))).toEqual({
      sessionId: "session",
      turnId: "turn",
      expectedHostId: "h",
      stopTargetToken: "issued-token",
    });
  });
  it.each([
    ["reconcile", reconcileWindowsStopAttempt],
    ["resume", resumeWindowsStopAttempt],
  ] as const)("scopes %s to the exact record revision", async (path, operation) => {
    const f = server({ ok: true, stopAttempt: attempt, queuePaused: true });
    expect((await operation(attempt)).queuePaused).toBe(true);
    expect(f.mock.calls[0][0]).toBe("/m/api/v1/codex/stop-attempt/" + path);
    expect(JSON.parse(String(f.mock.calls[0][1]?.body))).toEqual({
      sessionId: "session",
      turnId: "turn",
      expectedHostId: "h",
      attemptId: "attempt",
      revision: 4,
    });
  });
  it("accepts only the scoped 409 proof that Resume made no mutation", async () => {
    const receipt = {
      ok: false,
      error: "stop_target_unverified",
      resumeDelivery: "not_applied",
      hostId: attempt.hostId,
      sessionId: attempt.sessionId,
      turnId: attempt.turnId,
      attemptId: attempt.attemptId,
      revision: attempt.revision,
    };
    server(receipt, 409);
    expect(await resumeWindowsStopAttempt(attempt)).toMatchObject({
      ok: false,
      uncertain: false,
      resumeDelivery: "not_applied",
      resumeReference: {
        hostId: "h",
        sessionId: "session",
        turnId: "turn",
        attemptId: "attempt",
        revision: 4,
      },
    });
    // A generic denial does not prove a mutation was not applied. Neither
    // does a contradictory response or any different reference.
    for (const invalid of [
      { error: "stop_target_unverified", ok: false },
      { ...receipt, ok: true },
      { ...receipt, error: "server_failure" },
      { ...receipt, hostId: "other" },
      { ...receipt, sessionId: "other" },
      { ...receipt, turnId: "other" },
      { ...receipt, attemptId: "other" },
      { ...receipt, revision: 5 },
      { ...receipt, revision: "4" },
      { ...receipt, attemptId: undefined },
      { ...receipt, stopAttempt: { ...attempt, phase: "resumed" } },
    ]) {
      server(invalid, 409);
      await expect(resumeWindowsStopAttempt(attempt)).rejects.toThrow();
    }
    server(receipt, 409);
    await expect(reconcileWindowsStopAttempt(attempt)).rejects.toThrow();
    server(receipt, 202);
    expect((await resumeWindowsStopAttempt(attempt)).resumeDelivery).toBeUndefined();
  });
  it("distinguishes the proven zero-write receipt from other 409s and conservative 202", async () => {
    server({ ok: false, delivery: "not_sent", uncertain: false, reasonCode: "stop_not_sent" }, 409);
    expect((await interruptWindowsCodexTurn(target)).delivery).toBe("not_sent");
    server({ ok: false, reasonCode: "stop_state_busy" }, 409);
    await expect(interruptWindowsCodexTurn(target)).rejects.toThrow();
    server(
      {
        ok: false,
        uncertain: true,
        reasonCode: "stop_dispatch_unconfirmed",
        queuePaused: true,
        queuePauseKnown: false,
      },
      202
    );
    expect(await interruptWindowsCodexTurn(target)).toMatchObject({
      uncertain: true,
      queuePauseKnown: false,
    });
  });
});
