import { useLayoutEffect, useReducer, useRef, useState, useSyncExternalStore } from "react";
import i18n from "@/i18n";
import {
  ApiError,
  canEndMacRestore,
  fetchSessionOpenStatus,
  restorePairingMarker,
  retryRestorePairing,
  subscribeHostPlatform,
  sessionOpen,
  type ArchivedSession,
} from "./api";
import { currentPairingEpoch, isPairingEpochCurrent, subscribePairingEpoch } from "./pairing-epoch";
import { newOpenCodeCreateRequestId } from "./opencodeNativeApi";

type Props = { session: ArchivedSession; hostId: string | null; reason: string | null };
type Phase =
  | "idle"
  | "checking"
  | "pending"
  | "unknown"
  | "storage"
  | "confirmed"
  | "notSent"
  | "ended"
  | "local"
  | "accepted";
type Anchor = { attempt: string; legacy: boolean };

// 整对快照用于点击、回包和清理前的逐值比对。新标签没有本页副本时只能认领共享记录做核对。
function snapshot(tab: string | null, shared: string | null) {
  return tab === null && shared === null ? null : JSON.stringify([tab, shared]);
}
function read(key: string) {
  try {
    return snapshot(sessionStorage.getItem(key), localStorage.getItem(key));
  } catch {
    return undefined;
  }
}
function records(raw: string | null | undefined): [string | null, string | null] {
  return raw ? JSON.parse(raw) : [null, null];
}
function parseRecord(value: string | null, key: string): Anchor | null {
  try {
    const row = JSON.parse(value ?? "");
    return row?.key === key &&
      typeof row.attempt === "string" &&
      /^[a-f0-9]{32}$/.test(row.attempt) &&
      typeof row.legacy === "boolean"
      ? row
      : null;
  } catch {
    return null;
  }
}

function parse(raw: string | null | undefined, key: string): Anchor | null {
  const [tab, shared] = records(raw);
  if (tab === null || shared === null || tab === shared) return parseRecord(tab ?? shared, key);
  // 无号 pending 的第二次写只落到本页时，两个严格匹配的同号副本仍保留已见旧协议。
  const here = parseRecord(tab, key);
  const other = parseRecord(shared, key);
  return here?.legacy && other?.legacy === false && here.attempt === other.attempt ? here : null;
}

export default function ArchiveRestore(props: Props) {
  const epoch = useSyncExternalStore(subscribePairingEpoch, currentPairingEpoch);
  const [, refreshPairing] = useReducer((n: number) => n + 1, 0);
  const pairing = restorePairingMarker();
  const { session, hostId } = props;
  const storageKey =
    "tuvis.archive.restore:" +
    JSON.stringify([
      pairing,
      hostId,
      session.agentType,
      session.sessionId,
      session.instanceId ?? null,
    ]);
  return (
    <RestoreControls
      key={JSON.stringify([epoch, storageKey])}
      {...props}
      epoch={epoch}
      pairing={pairing}
      refreshPairing={refreshPairing}
      storageKey={storageKey}
    />
  );
}

function RestoreControls({
  session,
  hostId,
  reason,
  epoch,
  pairing,
  storageKey: key,
  refreshPairing,
}: Props & {
  epoch: number;
  pairing: string | null;
  refreshPairing: () => void;
  storageKey: string;
}) {
  const [raw, setRaw] = useState(() => read(key));
  const [tabRecord, sharedRecord] = records(raw);
  // 旧连接没有独立的配对标记。另一页换代后共享记录丢失，不能拿本页孤本向新设备核对或放弃。
  const unbound = pairing === "existing" && tabRecord !== null && sharedRecord === null;
  const anchor = unbound ? null : parse(raw, key);
  const [phase, setPhase] = useState<Phase>(() => (raw === null ? "idle" : "unknown"));
  const [recoverable, setRecoverable] = useState<string | null>(null);
  const [trust, setTrust] = useState(false);
  const [confirm, setConfirm] = useState(false);
  const running = useRef<AbortController | null>(null);
  useLayoutEffect(
    () => () => {
      running.current?.abort();
      running.current = null;
    },
    []
  );
  const locked = raw !== null;
  const invalid = locked && !anchor;
  const conflict =
    !anchor && tabRecord !== null && sharedRecord !== null && tabRecord !== sharedRecord;
  const busy = phase === "checking";
  const accepted = phase === "confirmed" || phase === "accepted";
  const mac = useSyncExternalStore(
    subscribeHostPlatform,
    () => !!hostId && canEndMacRestore(hostId)
  );
  const canAbandon =
    anchor && phase !== "storage" && (anchor.legacy || (mac && phase === "pending"));
  const available = () =>
    !!pairing && pairing === restorePairingMarker() && isPairingEpochCurrent(epoch);
  function sync(value: string | null | undefined) {
    setRecoverable(null);
    setRaw(value);
    setConfirm(false);
    setPhase(value === null ? "idle" : "unknown");
  }
  // 任何替换都先展示新状态，不能让旧点击变成新提交或删除后来者。
  function owns(expected: string | null | undefined) {
    if (!available()) {
      if (isPairingEpochCurrent(epoch)) refreshPairing();
      setPhase("storage");
      setConfirm(false);
      return false;
    }
    const actual = read(key);
    if (actual !== expected) {
      sync(actual);
      return false;
    }
    return true;
  }
  function replace(expected: string | null, next: string | null) {
    if (!owns(expected)) return false;
    const [tab, shared] = records(expected);
    try {
      if (next === null) sessionStorage.removeItem(key);
      else sessionStorage.setItem(key, next);
      // 两处不同只移除本页残留，绝不能覆盖或删除其他标签后来写入的尝试。
      if (tab !== null && shared !== null && tab !== shared && !parse(expected, key)) {
        sync(read(key));
        return false;
      }
      if (!owns(snapshot(next, shared))) return false;
      if (next !== shared) {
        if (next === null) localStorage.removeItem(key);
        else localStorage.setItem(key, next);
      }
      const updated = snapshot(next, next);
      if (read(key) === updated) {
        setRaw(updated);
        return true;
      }
    } catch {
      /* 写失败必须核对实际落盘值 */
    }
    sync(read(key));
    setPhase("storage");
    return false;
  }
  function forget() {
    if (running.current || !confirm || typeof raw !== "string") return;
    setConfirm(false);
    if (replace(raw, null)) setPhase("local");
  }
  async function run(abandon = false, recover = false) {
    if (!pairing) {
      retryRestorePairing();
      refreshPairing();
      return;
    }
    if (!hostId || running.current || accepted || !owns(raw)) return;
    if (phase === "storage" || invalid) {
      sync(read(key));
      return;
    }
    if (raw === undefined || (!locked && reason !== null) || (abandon && !canAbandon)) return;
    if (anchor?.legacy && !abandon) return;
    setConfirm(false);
    if (recover && (!recoverable || !anchor || !canEndMacRestore(hostId))) return;
    const attempt = (recover ? recoverable : anchor?.attempt) ?? newOpenCodeCreateRequestId();
    setRecoverable(null);
    let record = raw;
    if (recover || tabRecord === null) {
      const value =
        (recover ? null : sharedRecord) ?? JSON.stringify({ key, attempt, legacy: false });
      if (!replace(raw, value)) return;
      record = snapshot(value, value);
    }
    if (!owns(record)) return;
    const controller = new AbortController();
    running.current = controller;
    const timeout = setTimeout(() => {
      if (running.current !== controller) return;
      running.current = null;
      controller.abort();
      if (owns(record)) setPhase("unknown");
    }, 10000);
    controller.signal.addEventListener("abort", () => clearTimeout(timeout), { once: true });
    const current = () => running.current === controller && owns(record);
    function finish(result: Phase) {
      if (replace(record, null)) setPhase(result);
    }
    setPhase("checking");
    try {
      if (!anchor || abandon) {
        if (abandon && !anchor?.legacy && !canEndMacRestore(hostId)) {
          setPhase("unknown");
          return;
        }
        const reply = await sessionOpen(session.sessionId, {
          expectedHostId: hostId,
          agentType: session.agentType,
          restoreAttemptId: anchor?.legacy ? undefined : attempt,
          abandon,
          signal: controller.signal,
        });
        if (!current()) return;
        if (reply.restoreAttemptId === undefined) {
          // 既有无尝试号通道只接受明确旧回执。待确认后不再 POST 打开。
          if ((!abandon || anchor?.legacy) && reply.status === "opening") {
            setTrust(reply.trustPromptExpected === true);
            finish("accepted");
            return;
          }
          if (!abandon && reply.status === "pending") {
            if (replace(record, JSON.stringify({ key, attempt, legacy: true })))
              setPhase("pending");
            return;
          }
          if (anchor?.legacy && reply.status === "abandoned") {
            finish("ended");
            return;
          }
        }
        if (anchor?.legacy) {
          setPhase("unknown");
          return;
        }
        if (reply.restoreAttemptId === attempt) {
          if (reply.status === "abandoned") {
            finish("ended");
            return;
          }
          if (reply.status === "not_sent") {
            finish("notSent");
            return;
          }
          if (abandon && reply.status === "pending") {
            setPhase("pending");
            return;
          }
        }
      }
      // opening 仍需同号 GET 返回正式窗口身份。任何不明结果都不再提交。
      const status = await fetchSessionOpenStatus(
        session.sessionId,
        attempt,
        hostId,
        controller.signal
      );
      if (!current()) return;
      if (status.restoreAttemptId === attempt) {
        if (
          status.status === "confirmed" &&
          typeof status.windowIdentity === "string" &&
          status.windowIdentity.trim()
        ) {
          finish("confirmed");
          return;
        }
        if (status.status === "abandoned") {
          finish("ended");
          return;
        }
        if (status.status === "not_sent") {
          finish("notSent");
          return;
        }
        if (status.status === "pending") {
          setPhase("pending");
          return;
        }
      }
      setPhase("unknown");
    } catch (error) {
      if (!current()) return;
      setPhase("unknown");
      // 404 不能证明已发或未发。只接受原查询的提示，切换后仍须重新核对原号。
      if (
        !anchor ||
        abandon ||
        !(error instanceof ApiError) ||
        error.status !== 404 ||
        !canEndMacRestore(hostId)
      )
        return;
      const hint = error.data;
      const original = hint?.recoverableAttemptId;
      if (
        hint?.error === "not_found" &&
        hint.restoreAttemptId === attempt &&
        hint.sessionId === session.sessionId &&
        hint.expectedHostId === hostId &&
        typeof original === "string" &&
        /^[a-f0-9]{32}$/.test(original) &&
        original !== attempt
      ) {
        setRecoverable(original);
      }
    } finally {
      clearTimeout(timeout);
      if (running.current === controller) running.current = null;
    }
  }
  const t = (name: string) => i18n.t("mobile.archive." + name);
  const message =
    phase === "storage" || raw === undefined || !pairing
      ? t(!pairing ? "restorePairingStorage" : "restoreStorage")
      : invalid
        ? t(unbound ? "restoreUnbound" : conflict ? "restoreConflict" : "restoreCorrupt")
        : busy
          ? t("restoreChecking")
          : anchor?.legacy
            ? t("restoreLegacy")
            : locked
              ? t(phase === "pending" ? "restorePendingHint" : "restoreUnknown")
              : phase === "confirmed"
                ? t("restoreConfirmed")
                : phase === "accepted"
                  ? t("resumeAccepted")
                  : phase === "notSent"
                    ? t("restoreNotSent")
                    : phase === "ended"
                      ? t("restoreAbandoned")
                      : phase === "local"
                        ? t("restoreLocalDone")
                        : !hostId
                          ? i18n.t("mobile.workspace.hostIdentityPending")
                          : reason;
  return (
    <>
      <button
        type="button"
        data-testid="session-open"
        disabled={
          busy ||
          accepted ||
          !hostId ||
          (!locked && reason !== null) ||
          (!!anchor?.legacy && phase !== "storage") ||
          confirm
        }
        onClick={() => void run()}
        className="w-full rounded-lg bg-green-700 px-3 py-2 text-sm text-white enabled:hover:bg-green-800 disabled:opacity-50"
      >
        {busy
          ? t("restoreChecking")
          : accepted
            ? t("resumeSent")
            : invalid || !pairing || phase === "storage"
              ? t("restoreRetryStorage")
              : locked
                ? t(anchor?.legacy ? "restorePending" : "restoreCheck")
                : t("resume")}
      </button>
      {message && (
        <p
          role="status"
          data-testid="resume-status"
          className="mt-1 text-center text-xs text-[var(--mut)]"
        >
          <span
            data-testid={
              locked ? "session-open-pending-hint" : reason ? "resume-blocked-reason" : undefined
            }
          >
            {message}
          </span>
        </p>
      )}
      {trust && (
        <p data-testid="resume-trust-prompt" className="text-xs text-amber-700">
          {t("resumeTrustPrompt")}
        </p>
      )}
      {locked && !busy && typeof raw === "string" && (
        <div className="mt-2 flex flex-wrap justify-center gap-3 text-sm">
          {confirm ? (
            <>
              <p className="text-xs">{t(conflict ? "restoreConflict" : "restoreLocalWarning")}</p>
              <button type="button" data-testid="restore-forget-confirm" onClick={forget}>
                {t(conflict ? "restoreClearTab" : "restoreLocalConfirm")}
              </button>
              <button type="button" onClick={() => setConfirm(false)}>
                {t("restoreKeep")}
              </button>
            </>
          ) : (
            <>
              {recoverable && mac && anchor && phase === "unknown" && (
                <button
                  type="button"
                  data-testid="restore-recover"
                  className="underline"
                  onClick={() => void run(false, true)}
                >
                  {t("restoreRecover")}
                </button>
              )}
              {canAbandon && (
                <button
                  data-testid="session-abandon"
                  type="button"
                  className="underline"
                  onClick={() => void run(true)}
                >
                  {t(anchor?.legacy ? "restoreAbandon" : "restoreEndHost")}
                </button>
              )}
              <button
                type="button"
                className="underline"
                data-testid="restore-forget"
                onClick={() => setConfirm(true)}
              >
                {t("restoreLocal")}
              </button>
            </>
          )}
        </div>
      )}
    </>
  );
}
