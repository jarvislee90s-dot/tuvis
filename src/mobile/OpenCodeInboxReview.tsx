import { useLayoutEffect, useRef, useState } from "react";
import i18n from "@/i18n";
import { currentConfirmedHostId } from "./api";
import { currentPairingEpoch } from "./pairing-epoch";
import {
  abandonUnconfirmedOpenCodeAction,
  confirmOpenCodeActionUnknown,
  discoverInboxRetracts,
  isConclusiveAction,
  isUserAbandoned,
  OPENCODE_VERIFY_TIMEOUT_MS,
  readOpenCodeAction,
  verifyOpenCodeAction,
  type ActionView,
} from "./opencodeNativeApi";

type Discovery = {
  sessionId: string;
  windowIdentity: string;
  binding: string;
  itemId: string;
  revision: string;
  visibleIds: string[];
  position: number;
  listed?: ActionView;
  focusListed?: boolean;
  onLocate: (matches: ActionView[] | null, pending?: ActionView[]) => void;
};

type Props = (Discovery | { originalId: string }) & {
  hostId: string;
  pairingEpoch: number;
  confirmAllowed: boolean;
  onConcluded: (action: ActionView) => void;
  refresh: () => void;
};

const button =
  "rounded-full bg-[var(--cb)] px-2 py-0.5 text-xs text-[var(--tx)] disabled:opacity-40";
const copy = (key: string) => i18n.t(`mobile.openCodeNative.inbox.${key}`);

/** 只在当前视图内暂存本人原动作。无锚、无取稿意图，不加入普通清单的自动核对。 */
export function OpenCodeInboxReview(props: Props) {
  const { hostId, pairingEpoch, onConcluded, confirmAllowed, refresh } = props;
  const discovery = "originalId" in props ? undefined : props;
  const listed = discovery?.listed;
  const focusListed = discovery?.focusListed;
  const originalId = "originalId" in props ? props.originalId : listed?.actionId;
  const [rows, setRows] = useState<ActionView[]>(listed ? [listed] : []);
  const location = discovery
    ? i18n.t("mobile.openCodeNative.inbox.reviewPosition", { position: discovery.position })
    : copy("reviewOriginal");
  const label = useRef<HTMLParagraphElement>(null);
  useLayoutEffect(() => {
    if (listed && focusListed) {
      label.current?.scrollIntoView?.({ block: "center" });
      label.current?.focus({ preventScroll: true });
    }
  }, [listed, focusListed]);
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

  async function run(kind: "find" | "read" | "verify" | "abandon" | "confirm", id?: string) {
    if (active.current) return;
    const controller = new AbortController();
    active.current = controller;
    const current = () =>
      active.current === controller &&
      currentPairingEpoch() === pairingEpoch &&
      currentConfirmedHostId() === hostId;
    const { signal } = controller;
    setBusy(true);
    setNote("");
    // 同时覆盖未返回的响应体。超时后迟到的只读结果不再有处置资格。
    const timer = setTimeout(() => controller.abort(), OPENCODE_VERIFY_TIMEOUT_MS);
    const bounded = <T,>(request: Promise<T>) =>
      Promise.race([
        request,
        new Promise<never>((_, reject) =>
          signal.addEventListener("abort", () => reject(new Error("review expired")), {
            once: true,
          })
        ),
      ]);
    // 成功读取的 reasonCode 是原动作的历史失败原因。当前拒读由 HTTP 状态判定。
    const check = (action: ActionView) => {
      if (
        (action.reasonCode != null && typeof action.reasonCode !== "string") ||
        (action.runtimeDead !== undefined && typeof action.runtimeDead !== "boolean")
      )
        throw new Error("review refused");
      if (isUserAbandoned(action) || isConclusiveAction(action)) return false;
      if (!["unconfirmed", "acknowledged", "dispatching"].includes(action.state))
        throw new Error("review invalid");
      return true;
    };
    try {
      if (!current()) throw new Error("review changed");
      if (kind === "find") {
        if (!discovery) return;
        const {
          sessionId,
          windowIdentity,
          binding,
          itemId,
          revision,
          onLocate,
          visibleIds,
          position,
        } = discovery;
        onLocate(null);
        setRows([]);
        const ids = await bounded(
          discoverInboxRetracts(sessionId, windowIdentity, binding, itemId, revision, signal)
        );
        if (!current()) return;
        const found = await bounded(
          Promise.all(ids.map((actionId) => readOpenCodeAction(actionId, signal)))
        );
        if (!current()) return;
        const pending = found.filter(check);
        const matches = pending.filter((action) => visibleIds.includes(action.actionId));
        setRows(pending.filter((action) => !visibleIds.includes(action.actionId)));
        onLocate(matches, pending);
        if (matches.length)
          setNote(i18n.t("mobile.openCodeNative.inbox.reviewListed", { position }));
        for (const action of found) {
          if (!pending.includes(action)) onConcluded(action);
        }
        if (!pending.length) {
          if (!found.some(isUserAbandoned)) setNote(copy("reviewChanged"));
          refresh();
        }
        return;
      }
      if (!id) return;
      let result: ActionView;
      if (kind === "verify" || kind === "read") {
        result = await bounded(
          kind === "read" ? readOpenCodeAction(id, signal) : verifyOpenCodeAction(id, signal)
        );
      } else {
        if (
          !window.confirm(
            `${location} · ${copy(kind === "confirm" ? "reviewConfirmUnknown" : "reviewAbandon")}`
          )
        )
          return;
        if (!current()) return;
        const latest = await bounded(readOpenCodeAction(id, signal));
        if (!current()) return;
        if (
          !check(latest) ||
          latest.state === "dispatching" ||
          (kind === "confirm" && (!confirmAllowed || latest.runtimeDead !== true))
        ) {
          result = latest;
        } else {
          clearTimeout(timer);
          result = await (kind === "confirm"
            ? confirmOpenCodeActionUnknown(id)
            : abandonUnconfirmedOpenCodeAction(id));
        }
      }
      if (!current()) return;
      if (check(result)) {
        setRows((prev) =>
          originalId ? [result] : prev.map((row) => (row.actionId === id ? result : row))
        );
        setNote(copy("reviewPending"));
      } else {
        setRows((prev) => prev.filter((row) => row.actionId !== id));
        if (!isUserAbandoned(result)) setNote(copy("reviewChanged"));
        onConcluded(result);
        refresh();
      }
    } catch {
      if (current()) {
        setRows([]);
        setNote(copy("reviewFailed"));
      }
    } finally {
      clearTimeout(timer);
      if (active.current === controller) {
        active.current = null;
        setBusy(false);
      }
    }
  }

  return (
    <div className="mt-1 space-y-1">
      {originalId && (!discovery || !rows.length) && (
        <>
          <p>{copy("reviewUnlocated")}</p>
          <button
            type="button"
            className={button}
            disabled={busy}
            data-testid="inbox-review-read"
            onClick={() => void run("read", originalId)}
          >
            {copy("reviewRead")}
          </button>
          {!rows.length && (
            <button
              type="button"
              className={button}
              disabled={busy}
              data-testid="native-action-verify"
              data-action-id={originalId}
              onClick={() => void run("verify", originalId)}
            >
              {i18n.t("mobile.openCodeNative.unresolvedActions.verify")}
            </button>
          )}
        </>
      )}
      {listed ? (
        <p ref={label} tabIndex={-1} className="font-medium">
          {location}
        </p>
      ) : (
        discovery && (
          <button
            type="button"
            className={button}
            data-testid="inbox-review-find"
            disabled={busy}
            onClick={() => void run("find")}
          >
            {busy
              ? i18n.t("mobile.openCodeNative.unresolvedActions.verifying")
              : copy("reviewFind")}
          </button>
        )
      )}
      {note && <p role="status">{note}</p>}
      {rows.map(({ actionId, state, runtimeDead }, index) => (
        <div key={actionId} className="flex flex-wrap items-center gap-1">
          {rows.length > 1 && <span>#{index + 1}</span>}
          {state === "dispatching" && <span>{copy("reviewRunning")}</span>}
          <button
            type="button"
            className={button}
            disabled={busy}
            data-testid={originalId ? "native-action-verify" : "inbox-review-verify"}
            data-action-id={originalId}
            onClick={() => void run("verify", actionId)}
          >
            {i18n.t("mobile.openCodeNative.unresolvedActions.verify")}
          </button>
          {state !== "dispatching" && (
            <>
              <button
                type="button"
                className={button}
                disabled={busy}
                data-testid={originalId ? "native-action-abandon" : "inbox-review-abandon"}
                data-action-id={originalId}
                onClick={() => void run("abandon", actionId)}
              >
                {i18n.t("mobile.openCodeNative.unresolvedActions.abandon")}
              </button>
              {runtimeDead === true && confirmAllowed && (
                <button
                  type="button"
                  className={button}
                  disabled={busy}
                  data-testid={
                    originalId ? "native-action-confirm-unknown" : "inbox-review-confirm"
                  }
                  data-action-id={originalId}
                  onClick={() => void run("confirm", actionId)}
                >
                  {i18n.t("mobile.openCodeNative.confirmUnknown")}
                </button>
              )}
            </>
          )}
        </div>
      ))}
    </div>
  );
}
