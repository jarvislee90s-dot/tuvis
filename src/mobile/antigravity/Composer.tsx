import { StopTurn, stopKey } from "./StopTurn";
import { readPendingSlot, currentDecisions, checkNamespace } from "./pendingDrafts";
import { prefix, recall, subscribeMarkers, limitedStorage } from "./markers";
import Files from "./Files";
import { readyIds, attachmentMarkup } from "../attachments";
import Outbox from "./Outbox";
import { newPageScope, useDraft } from "./drafts";
import InputStatusArea from "../input-status";
import { AgyTraceContext } from "./trace";
import {
  useContext,
  useSyncExternalStore,
  useState,
  useLayoutEffect,
  useCallback,
  useRef,
} from "react";
import i18n from "@/i18n";
import { stopEnabled, cliIntent, validQueuePage, type ControlView } from "./api";
import { useAction } from "./useAction";
import { currentPairingEpoch } from "../pairing-epoch";

type Props = {
  view: ControlView;
  refresh: () => void;
  onObserved?: () => void;
  active?: boolean;
  windowKey?: string;
  epoch?: number;
  expire?: (retry?: boolean, structured?: boolean) => void;
  recovery?: { viewId: string; actionId: string };
  reader?: { declared?: boolean; draftScope?: string; reason?: string; recheck: () => void };
};
type EditorFacts = {
  reader: Props["reader"];
  active: boolean;
  recovery: boolean;
  intent: ReturnType<typeof cliIntent>;
  validQueue: boolean;
  pending: boolean;
};
type EditorState = { writable: boolean; reason?: string };
export function resolveEditorState({
  reader,
  active,
  recovery,
  intent,
  validQueue,
  pending,
}: EditorFacts): EditorState {
  const writable =
    active &&
    !recovery &&
    !pending &&
    !reader?.reason &&
    (intent === "send" || (intent === "queue" && validQueue));
  const reason =
    reader && !writable
      ? reader.reason && !["checking", "noCapability"].includes(reader.reason)
        ? reader.reason
        : pending || recovery
          ? "action_pending"
          : (reader.reason ?? "checking")
      : undefined;
  return { writable, reason };
}
const button =
  "min-h-11 rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] px-3 text-sm text-[var(--accent-label)] disabled:opacity-50";

export default function Composer(props: Props) {
  const { view, epoch = currentPairingEpoch(), windowKey, recovery, reader, active = true } = props;
  const [pageScope] = useState(newPageScope);
  const trace = useContext(AgyTraceContext);
  const [editing, setEditing] = useState(false);
  const target = JSON.stringify([epoch, windowKey, view.hostId, view.sessionId, view.form]);
  const identity = JSON.stringify([target, reader?.draftScope]);
  // 旧协议失去声明或已明确换根、换进程后，不再沿用此前的物理身份。
  // 失焦或正在重查没有提供身份变化证据，仍保留同窗草稿。
  const legacyIdentityLost =
    !reader?.draftScope &&
    (reader?.declared === false ||
      reader?.reason === "root_changed" ||
      reader?.reason === "birth_changed");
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
    if (legacyIdentityLost) setPrevious(undefined);
    else if (id) setPrevious({ target: identity, id });
    else if (view.viewId != null || view.outbox || view.binding)
      setPrevious((old) =>
        old?.target === identity &&
        (!view.viewId || old.id === view.viewId) &&
        (!view.outbox || old.id === view.outbox.viewId)
          ? old
          : undefined
      );
  }, [id, identity, legacyIdentityLost, view.viewId, view.outbox, view.binding]);
  const viewId =
    id ??
    (!legacyIdentityLost &&
    previous?.target === identity &&
    !view.binding &&
    (view.viewId == null || view.viewId === previous.id) &&
    (!view.outbox || view.outbox.viewId === previous.id)
      ? previous.id
      : undefined);
  // 编辑器按阅读目标常驻，执行器只在可核实物理身份时挂载。换票不重建 textarea。
  // 冷挂核对可能比第一张票先结算。刷新期间保持回执组件，不能将回执身份用作编辑身份。
  const checkId = recovery?.viewId;
  const [lastCheck, setLastCheck] = useState<{ identity: string; id: string }>();
  useLayoutEffect(() => {
    if (checkId) setLastCheck({ identity, id: checkId });
    else if (viewId || legacyIdentityLost) setLastCheck(undefined);
  }, [identity, checkId, viewId, legacyIdentityLost]);
  const physical =
    recovery?.viewId ?? viewId ?? (lastCheck?.identity === identity ? lastCheck.id : undefined);
  const owner = windowKey ?? JSON.stringify([epoch, view.hostId, view.sessionId, view.form]);
  const scope = reader?.draftScope
    ? { original: reader.draftScope }
    : ((!reader ? physical : viewId) ?? pageScope);
  const actionOwner = JSON.stringify([epoch, view.hostId, view.sessionId, view.form, physical]);
  const local = useDraft(owner, scope, "cli", viewId, actionOwner);
  useLayoutEffect(() => {
    // 原窗投影可跨服务保留文字，已上传的对象只属于原物理视图，换代后需重新选择。
    const old = local.snapshot();
    if (viewId && old?.attachmentView && old.attachmentView !== viewId) {
      local.update(
        old.text,
        old.actionId,
        old.items.map((item) => ({ ...item, status: "failed", objectId: undefined }))
      );
    }
  }, [local, viewId]);
  const weak = useDraft(owner, pageScope);
  const intent = cliIntent(view);
  const pending = useSyncExternalStore(
    subscribeMarkers,
    () =>
      !!physical &&
      !!recall(prefix + JSON.stringify([view.hostId, view.sessionId, "cli", "send", physical]))
  );
  const limited = useSyncExternalStore(
    subscribeMarkers,
    () =>
      !!checkId &&
      limitedStorage(
        view.hostId,
        view.sessionId,
        view.form,
        checkId,
        checkNamespace(view.hostId, view.sessionId, checkId)
      )
  );
  const { writable, reason } = resolveEditorState({
    reader,
    active,
    recovery: !!recovery,
    intent,
    validQueue: validQueuePage(view.outbox),
    pending,
  });
  const editor =
    !!reader ||
    (!recovery &&
      active &&
      !!physical &&
      (writable || pending || editing || !!local.draft || !!local.items.length));
  const canRetrieve =
    reader && scope !== pageScope && !!weak.draft && !local.draft && !local.items.length;
  if ((!reader && !physical) || (!reader && !active && !recovery)) return null;
  return (
    <footer className="grid max-h-[60dvh] min-w-0 shrink-0 grid-cols-[minmax(0,1fr)_auto] items-end gap-x-2 overflow-y-auto border-t border-[var(--stroke-subtle)] p-3 empty:hidden">
      {limited && (
        <p role="alert" className="col-span-full text-xs">
          {i18n.t("mobile.antigravity.pendingCard.storageLimited")}
        </p>
      )}
      {reason && reader && (
        <div className="col-span-full">
          <InputStatusArea
            entries={[
              {
                tone: "blocked",
                dedupeKey: "agy-send",
                content: (
                  <div className="flex items-center gap-2 text-[var(--mut)]">
                    <span
                      className="min-w-0 flex-1"
                      data-testid="agy-send-unavailable"
                      data-reason={reason}
                    >
                      {i18n.t("mobile.antigravity.localOnly")} ·{" "}
                      {i18n.t(`mobile.antigravity.sendUnavailable.${reason}`)}
                    </span>
                    <button
                      type="button"
                      data-testid="agy-recheck"
                      className="min-h-10 shrink-0 text-[var(--accent-label)]"
                      onClick={reader.recheck}
                    >
                      {i18n.t("mobile.antigravity.recheck")}
                    </button>
                  </div>
                ),
              },
            ]}
          />
        </div>
      )}
      {canRetrieve && (
        <div className="col-span-full mb-2 text-xs">
          {i18n.t("mobile.antigravity.draftDetached")}{" "}
          <button
            className={button}
            onClick={() => {
              const old = weak.snapshot();
              if (
                !old?.text ||
                local.snapshot()?.text ||
                local.snapshot()?.items.length ||
                epoch !== currentPairingEpoch()
              )
                return;
              local.update(old.text);
              weak.update("");
            }}
          >
            {i18n.t("mobile.antigravity.retrieveDraft")}
          </button>
        </div>
      )}
      {editor && (
        <textarea
          key={JSON.stringify([owner, scope])}
          onFocus={() => setEditing(true)}
          onBlur={() => setEditing(false)}
          onDrop={(event) => {
            if (event.dataTransfer.files?.length) event.preventDefault();
          }}
          rows={2}
          className="order-last col-start-1 min-w-0 resize-none rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] p-2 text-base"
          aria-label={i18n.t("mobile.antigravity.draft")}
          value={local.draft}
          onChange={(e) => {
            if (!local.revision) trace?.skip("C1.02", "local_only");
            local.update(e.target.value);
          }}
        />
      )}
      {physical ? (
        <Executor
          key={JSON.stringify([target, physical])}
          {...props}
          physical={physical}
          local={local}
          editor={editor}
          writable={writable}
        />
      ) : (
        editor && (
          <button className={button + " order-last col-start-2"} disabled>
            {i18n.t("mobile.antigravity.send")}
          </button>
        )
      )}
    </footer>
  );
}
function Executor({
  physical,
  local,
  editor,
  writable,
  reader,
  view,
  refresh,
  onObserved,
  active = true,
  epoch = currentPairingEpoch(),
  expire = () => {},
  recovery,
}: Props & {
  physical: string;
  local: ReturnType<typeof useDraft>;
  editor: boolean;
  writable: boolean;
}) {
  const [choosing, setChoosing] = useState(false);
  const [retry, setRetry] = useState(false);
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
  const {
    state,
    notFound,
    displayedId,
    ledgerMissing,
    confirmationBlocked,
    loading,
    check,
    submit,
    manualConfirm,
    sizeError,
    hasPendingSend,
  } = useAction({
    viewId: physical,
    queueOnly,
    objectIds,
    host: view.hostId,
    sid: view.sessionId,
    epoch,
    active: active || !!recovery,
    expire,
    refresh,
    onObserved,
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
  const hasMarker = !!recall(
    prefix + JSON.stringify([view.hostId, view.sessionId, view.form ?? "cli", "send", physical])
  );
  const pending =
    state === "accepted" || state === "unknown" || state === "checking" || state === "observed";
  const queuePending = () =>
    ["outbox", "deferred"].some(
      (kind) =>
        !!recall(prefix + JSON.stringify([view.hostId, view.sessionId, "cli", kind, physical]))
    );
  const hasQueueEdit = useSyncExternalStore(subscribeMarkers, queuePending);
  const stopSlot = readPendingSlot(stopKey(epoch, view));
  const stop =
    !recovery &&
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
    !recovery && (stop || stopSlot?.state === "checking") ? (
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
  if (
    (!reader && !active && !recovery) ||
    (!stop && !choosing && !editor && !state && !visiblePage && !recovery)
  )
    return null;
  const limit =
    new TextEncoder().encode(body).byteLength > 32768
      ? "textTooLarge"
      : view.binding
        ? sizeError(view.binding, draft)
        : undefined;
  const markup = /<\s*(?:image|file)\s+[^>]*(?:path|src)\s*=/i.test(draft);
  const disabled =
    !writable ||
    hasPendingSend() ||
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
  const notFoundNotice = notFound ? (
    <p role="alert" data-testid="agy-action-not-found" className="mb-2 text-xs text-[var(--mut)]">
      {i18n.t(
        ledgerMissing
          ? "mobile.antigravity.actionLedgerMissing"
          : "mobile.antigravity.actionNotFound"
      )}
    </p>
  ) : null;
  return (
    <>
      <div className="col-span-full min-w-0 empty:hidden">
        {notFoundNotice}
        {visiblePage && (!recovery || page?.viewId === physical) && (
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
        {!recovery && (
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
        )}
        {!recovery && !!items.length && !!intent && !attached && (
          <div role="status">
            {i18n.t("mobile.antigravity.outbox.attachments", { count: items.length })}
            <button className={button} onClick={() => update(draft, undefined, [])}>
              {i18n.t("mobile.antigravity.outbox.remove")}
            </button>
          </div>
        )}
        {(state || hasMarker) && (
          <div className="flex flex-wrap items-center gap-2">
            <span role="status">{i18n.t(`mobile.antigravity.delivery.${state ?? "unknown"}`)}</span>
            {writable && state === "notSent" && !retry && (
              <button className={button} disabled={disabled} onClick={() => setRetry(true)}>
                {i18n.t("mobile.antigravity.prepareRetry")}
              </button>
            )}
            {(pending || hasMarker) && (
              <button className={button} disabled={loading} onClick={() => void check()}>
                {i18n.t("mobile.antigravity.check")}
              </button>
            )}
            {(active || !!recovery) && state === "observed" && (
              <button
                key={JSON.stringify([displayedId, state])}
                data-testid="agy-confirm-observed"
                className={button}
                disabled={loading || confirmationBlocked}
                onClick={() => void manualConfirm("observed")}
              >
                {i18n.t("mobile.antigravity.manualConfirm")}
              </button>
            )}
            {(active || !!recovery) && state === "unknown" && (
              <button
                key={JSON.stringify([displayedId, state])}
                data-testid="agy-confirm-not-observed"
                className={button}
                disabled={loading || confirmationBlocked}
                onClick={() => void manualConfirm("notObserved")}
              >
                {i18n.t("mobile.antigravity.manualNotObserved")}
              </button>
            )}
          </div>
        )}
        {editor && (
          <>
            {writable && (
              <p className="mb-2 text-xs text-[var(--mut)]">
                {i18n.t("mobile.antigravity.warning")}
              </p>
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
          </>
        )}
      </div>
      {stopControl && <div className="order-last col-start-2">{stopControl}</div>}
      {!stop &&
        editor &&
        (writable || reader || !!intent) &&
        (state !== "notSent" || retry || (!writable && !!reader)) && (
          <button
            key={retry ? "retry" : "send"}
            onKeyDown={(event) => {
              if (event.repeat && (event.key === "Enter" || event.key === " "))
                event.preventDefault();
            }}
            className={button + " order-last col-start-2"}
            disabled={disabled}
            onClick={() => {
              if (
                disabled ||
                hasPendingSend() ||
                local.snapshot()?.revision !== local.revision ||
                (view.ticketDeadline !== undefined && Date.now() >= view.ticketDeadline) ||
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
    </>
  );
}
