import { StopTurn, stopKey } from "./StopTurn";
import { readPendingSlot, currentDecisions } from "./pendingDrafts";
import { prefix, recall, subscribeMarkers } from "./markers";
import Files from "./Files";
import { readyIds, attachmentMarkup } from "../attachments";
import Outbox from "./Outbox";
import { useDraft } from "./drafts";
import { useSyncExternalStore, useState, useLayoutEffect, useCallback, useRef } from "react";
import i18n from "@/i18n";
import { stopEnabled, cliIntent, validQueuePage, type ControlView } from "./api";
import { useAction } from "./useAction";
import { currentPairingEpoch } from "../pairing-epoch";

export default function Composer(props: Parameters<typeof Editor>[0]) {
  const { view, epoch, windowKey } = props;
  const target = JSON.stringify([epoch, windowKey, view.hostId, view.sessionId, view.form]);
  const [previous, setPrevious] = useState<{ target: string; id: string }>();
  const id = cliIntent(view)
    ? (view.viewId ?? view.outbox?.viewId)
    : view.form === "cli" &&
        view.binding &&
        typeof view.viewId === "string" &&
        view.viewId.trim() &&
        (!view.outbox || view.outbox.viewId === view.viewId)
      ? view.viewId
      : undefined;
  useLayoutEffect(() => {
    if (id) setPrevious({ target, id });
    else if (view.viewId != null || view.outbox || view.binding)
      setPrevious((old) =>
        old?.target === target &&
        (!view.viewId || old.id === view.viewId) &&
        (!view.outbox || old.id === view.outbox.viewId)
          ? old
          : undefined
      );
  }, [id, target, view.viewId, view.outbox, view.binding]);
  const viewId =
    id ??
    (previous?.target === target &&
    !view.binding &&
    (view.viewId == null || view.viewId === previous.id) &&
    (!view.outbox || view.outbox.viewId === previous.id)
      ? previous.id
      : undefined);
  if (!viewId) return null;
  return <Editor key={JSON.stringify([target, viewId])} {...props} physical={viewId} />;
}
function Editor({
  physical = "",
  view,
  refresh,
  active = true,
  windowKey,
  epoch = currentPairingEpoch(),
  expire = () => {},
}: {
  physical?: string;
  view: ControlView;
  refresh: () => void;
  active?: boolean;
  windowKey?: string;
  epoch?: number;
  expire?: () => void;
}) {
  const [choosing, setChoosing] = useState(false);
  const [retry, setRetry] = useState(false);
  const [editing, setEditing] = useState(false);
  const intent = cliIntent(view);
  const queueOnly = intent === "queue";
  const page =
    active &&
    intent &&
    (intent === "manageQueue" || view.allowed.includes("queue")) &&
    validQueuePage(view.outbox)
      ? view.outbox
      : undefined;
  const [previous, setPrevious] = useState(page);
  useLayoutEffect(() => {
    if (page || view.binding) setPrevious(page);
  }, [page, view.binding]);
  const visiblePage = page ?? (!view.binding ? previous : undefined);
  const local = useDraft(
    windowKey ?? JSON.stringify([epoch, view.hostId, view.sessionId, view.form]),
    physical
  );
  const { draft, update, confirmed, items } = local;
  const ids = readyIds(items);
  const objectIds = ids ?? [];
  const attached = view.allowed?.includes("attach") && !!intent && intent !== "manageQueue";
  const body = [draft, attachmentMarkup(items)].filter(Boolean).join("\n");
  const restoring = useRef(false);
  const [merging, setMerging] = useState(false);
  const setRestoring = useCallback((value: boolean) => {
    restoring.current = value;
    setMerging(value);
  }, []);
  const { state, loading, check, submit, sizeError, hasPendingSend } = useAction({
    viewId: physical,
    queueOnly,
    objectIds,
    host: view.hostId,
    sid: view.sessionId,
    epoch,
    active,
    expire,
    refresh,
    confirmed,
    submitted: (id) => update(draft, id),
    invalid: (id, index) => {
      const d = local.snapshot();
      if (d?.items.some((f) => f.submitted?.actionId === id))
        update(
          d.text,
          undefined,
          d.items.map((f) =>
            f.submitted?.actionId === id && f.submitted.index === index
              ? { ...f, status: "failed" }
              : f
          )
        );
    },
  });
  const writable = active && (intent === "send" || (queueOnly && !!page));
  const pending = state === "accepted" || state === "unknown" || state === "checking";
  const editor = writable || editing || !!draft || items.length > 0;
  const queuePending = () =>
    ["outbox", "deferred"].some(
      (kind) =>
        !!recall(prefix + JSON.stringify([view.hostId, view.sessionId, "cli", kind, physical]))
    );
  const hasQueueEdit = useSyncExternalStore(subscribeMarkers, queuePending);
  const stopSlot = readPendingSlot(stopKey(epoch, view));
  const stop =
    active &&
    stopEnabled(view) &&
    !draft &&
    !items.length &&
    !merging &&
    !choosing &&
    !pending &&
    !loading &&
    !hasPendingSend() &&
    !stopSlot?.actionId &&
    stopSlot?.state !== "applied" &&
    !currentDecisions(epoch, view).some((a) => a.kind !== "stop") &&
    !hasQueueEdit;
  const stopControl =
    stop || stopSlot?.state === "checking" ? (
      <StopTurn
        blocked={() =>
          queuePending() ||
          hasPendingSend() ||
          restoring.current ||
          currentDecisions(epoch, view).some((a) => a.kind === "steer")
        }
        key={JSON.stringify([view.turn, view.binding])}
        view={view}
        epoch={epoch}
        refresh={refresh}
        expire={expire}
        button="min-h-11 rounded-lg border border-[var(--control-edge)] px-3 text-sm"
      />
    ) : null;
  if (!active || (!stop && !choosing && !editor && !state && !visiblePage)) return null;
  const limit =
    new TextEncoder().encode(body).byteLength > 32768
      ? "textTooLarge"
      : view.binding
        ? sizeError(view.binding, draft)
        : undefined;
  const markup = /<\s*(?:image|file)\s+[^>]*(?:path|src)\s*=/i.test(draft);
  const disabled =
    !!stopSlot?.actionId ||
    merging ||
    !ids ||
    (items.length > 0 && !attached) ||
    markup ||
    pending ||
    loading ||
    (!draft.trim() && !items.length) ||
    draft.includes("\0") ||
    !!limit;
  const button =
    "min-h-11 rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] px-3 text-sm text-[var(--accent-label)] disabled:opacity-50";
  return (
    <footer
      hidden={!stop && !editor && !state && !page}
      className="max-h-[60dvh] min-w-0 shrink-0 overflow-y-auto border-t border-[var(--stroke-subtle)] p-3"
    >
      {visiblePage && (
        <Outbox
          key={visiblePage.viewId}
          trusted={!!page}
          view={view}
          page={visiblePage}
          epoch={epoch}
          refresh={refresh}
          expire={expire}
          local={local}
          setRestoring={setRestoring}
          sending={pending || loading}
          hasPendingSend={hasPendingSend}
          button={button}
        />
      )}
      <Files
        choosing={choosing}
        setChoosing={setChoosing}
        local={local}
        view={view}
        viewId={physical}
        epoch={epoch}
        button={button}
        enabled={writable && attached && !pending && !loading && !merging}
      />
      {!!items.length && !!intent && !attached && (
        <div role="status">
          {i18n.t("mobile.antigravity.outbox.attachments", { count: items.length })}
          <button className={button} onClick={() => update(draft, undefined, [])}>
            {i18n.t("mobile.antigravity.outbox.remove")}
          </button>
        </div>
      )}
      {state && (
        <div className="flex flex-wrap items-center gap-2">
          <span role="status">{i18n.t(`mobile.antigravity.delivery.${state}`)}</span>
          {writable && state === "notSent" && !retry && (
            <button className={button} disabled={disabled} onClick={() => setRetry(true)}>
              {i18n.t("mobile.antigravity.prepareRetry")}
            </button>
          )}
          {pending && (
            <button className={button} disabled={loading} onClick={() => void check()}>
              {i18n.t("mobile.antigravity.check")}
            </button>
          )}
        </div>
      )}
      {!editor && stopControl}
      {editor && (
        <>
          {writable && (
            <p className="mb-2 text-xs text-[var(--mut)]">{i18n.t("mobile.antigravity.warning")}</p>
          )}
          {markup && (
            <p role="alert" className="mb-2 text-xs">
              {i18n.t("mobile.antigravity.uploadInstead")}
            </p>
          )}
          {limit && (
            <p role="alert" className="mb-2 text-xs">
              {i18n.t(`mobile.antigravity.${limit}`)}
            </p>
          )}
          <div className="flex min-w-0 items-end gap-2">
            <textarea
              onFocus={() => setEditing(true)}
              onBlur={() => setEditing(false)}
              rows={2}
              className="min-w-0 flex-1 resize-none rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] p-2 text-base"
              aria-label={i18n.t("mobile.antigravity.draft")}
              value={draft}
              onChange={(e) => {
                update(e.target.value);
              }}
            />
            {stopControl}
            {!stop && writable && (state !== "notSent" || retry) && (
              <button
                key={retry ? "retry" : "send"}
                onKeyDown={(event) => {
                  if (event.repeat && (event.key === "Enter" || event.key === " "))
                    event.preventDefault();
                }}
                className={button}
                disabled={disabled}
                onClick={() => {
                  if (
                    disabled ||
                    restoring.current ||
                    !view.binding ||
                    items.some((f) => f.expiresAt && f.expiresAt <= Date.now())
                  )
                    return;
                  setRetry(false);
                  void submit(view.binding, draft);
                }}
              >
                {i18n.t(
                  queueOnly
                    ? "mobile.antigravity.outbox.add"
                    : retry
                      ? "mobile.antigravity.confirmRetry"
                      : "mobile.antigravity.send"
                )}
              </button>
            )}
          </div>
        </>
      )}
    </footer>
  );
}
