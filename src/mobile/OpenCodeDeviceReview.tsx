import { useLayoutEffect, useRef, useState } from "react";
import i18n from "@/i18n";
import { currentConfirmedHostId } from "./api";
import { currentPairingEpoch } from "./pairing-epoch";
import {
  abandonUnconfirmedOpenCodeAction,
  fetchOpenCodeSessionActions,
  isConclusiveAction,
  isUserAbandoned,
  OPENCODE_VERIFY_TIMEOUT_MS,
  readOpenCodeAction,
  verifyOpenCodeAction,
  type OpenCodeActionListEntry,
} from "./opencodeNativeApi";

const copy = (key: string) => i18n.t(`mobile.openCodeNative.previous.${key}`);
const pending = (state: string) => ["dispatching", "acknowledged", "unconfirmed"].includes(state);
const button = "underline disabled:opacity-40";

// 无窗清单仅证明同设备、同 SID。临时行不进入本窗锚、选项或投递状态。
export function OpenCodeDeviceReview({
  sessionId,
  hostId,
  epoch,
  represented,
  refresh,
}: {
  sessionId: string;
  hostId: string;
  epoch: number;
  represented: (string | null | undefined)[];
  refresh: () => void;
}) {
  const [rows, setRows] = useState<OpenCodeActionListEntry[]>([]);
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);
  const active = useRef<AbortController | null>(null);
  useLayoutEffect(
    () => () => {
      active.current?.abort();
      active.current = null;
    },
    []
  );

  async function run(row?: OpenCodeActionListEntry, abandon = false) {
    if (active.current) return;
    const controller = new AbortController();
    active.current = controller;
    const current = () =>
      active.current === controller &&
      currentConfirmedHostId() === hostId &&
      currentPairingEpoch() === epoch;
    const { signal } = controller;
    const timer = setTimeout(() => controller.abort(), OPENCODE_VERIFY_TIMEOUT_MS);
    const bounded = <T,>(request: Promise<T>) =>
      Promise.race([
        request,
        new Promise<never>((_, reject) =>
          signal.addEventListener("abort", () => reject(new Error("expired")), { once: true })
        ),
      ]);
    setBusy(true);
    setNote("");
    try {
      if (!current()) return;
      if (!row) {
        setRows([]);
        const found = await bounded(fetchOpenCodeSessionActions(sessionId));
        if (!current()) return;
        const items = found.filter(
          (item) =>
            pending(item.state) &&
            item.reasonCode !== "user_abandoned" &&
            !represented.includes(item.actionId)
        );
        if (
          items.some((item) => !/^[A-Za-z0-9_]+$/.test(item.actionId)) ||
          new Set(items.map((item) => item.actionId)).size !== items.length
        )
          throw Error("invalid list");
        setRows(items);
        setNote(copy(items.length ? "deviceScope" : "deviceEmpty"));
        return;
      }
      const id = row.actionId;
      if (
        abandon &&
        (row.state === "dispatching" ||
          !window.confirm(`${row.operation} · ${id}\n${copy("deviceConfirm")}`) ||
          !current())
      )
        return;
      let result = await bounded(
        abandon ? readOpenCodeAction(id, signal) : verifyOpenCodeAction(id, signal)
      );
      if (!current()) return;
      if (
        (result.reasonCode != null && typeof result.reasonCode !== "string") ||
        (result.runtimeDead !== undefined && typeof result.runtimeDead !== "boolean")
      )
        throw Error("invalid action");
      if (
        abandon &&
        !isUserAbandoned(result) &&
        (result.state === "unconfirmed" || result.state === "acknowledged")
      ) {
        clearTimeout(timer);
        result = await abandonUnconfirmedOpenCodeAction(id);
        if (!current()) return;
      }
      if (isUserAbandoned(result) || isConclusiveAction(result)) {
        setRows((prev) => prev.filter((item) => item.actionId !== id));
        setNote(
          isUserAbandoned(result)
            ? i18n.t("mobile.openCodeNative.inbox.reviewAbandoned")
            : copy("deviceChanged")
        );
        refresh();
      } else if (pending(result.state)) {
        setRows((prev) =>
          prev.map((item) => (item.actionId === id ? { ...item, state: result.state } : item))
        );
        setNote(i18n.t("mobile.openCodeNative.inbox.reviewPending"));
      } else throw Error("invalid action");
    } catch {
      if (current()) setNote(i18n.t("mobile.openCodeNative.unresolvedActions.checkFailed"));
    } finally {
      clearTimeout(timer);
      if (active.current === controller) {
        active.current = null;
        setBusy(false);
      }
    }
  }

  return (
    <section data-testid="device-review" className="mb-2 space-y-1 text-xs break-all">
      <button
        type="button"
        className={button}
        disabled={busy}
        data-testid="device-review-find"
        onClick={() => void run()}
      >
        {copy("deviceFind")}
      </button>
      {note && <p role="status">{note}</p>}
      {rows.map((row) => (
        <div key={row.actionId} className="flex flex-wrap gap-2">
          <span>
            {row.operation} · {row.actionId}
          </span>
          <button
            type="button"
            className={button}
            disabled={busy}
            data-testid="device-review-verify"
            onClick={() => void run(row)}
          >
            {i18n.t("mobile.openCodeNative.unresolvedActions.verify")}
          </button>
          {row.state === "dispatching" ? (
            <span>{i18n.t("mobile.openCodeNative.inbox.reviewRunning")}</span>
          ) : (
            <button
              type="button"
              className={button}
              disabled={busy}
              data-testid="device-review-abandon"
              onClick={() => void run(row, true)}
            >
              {i18n.t("mobile.openCodeNative.unresolvedActions.abandon")}
            </button>
          )}
        </div>
      ))}
    </section>
  );
}
