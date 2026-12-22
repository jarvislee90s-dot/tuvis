import { useSyncExternalStore, useLayoutEffect, useRef, useState } from "react";
import i18n from "@/i18n";
import { ApiError } from "../api";
import { currentPairingEpoch } from "../pairing-epoch";
import { newActionId } from "../codexIpcApi";
import {
  holdsItem,
  reconcileSteer,
  subscribeTurnActions,
  currentDecisions,
  readPendingSlot,
  writePendingSlot,
} from "./pendingDrafts";
import { stopKey } from "./StopTurn";
import {
  releaseEditSlot,
  deferMarker,
  finishDeferred,
  retryRetired,
  reservedMarker,
  prefix,
  recall,
  remember,
} from "./markers";
import {
  sendAgy,
  stopEnabled,
  validQueuePage,
  actionSizeError,
  editOutbox,
  getOutbox,
  getAgyReceipt,
  ownsReceipt,
  restoreDraft,
  revoked,
  type ControlView,
  type OutboxView,
  type QueueEdit,
  type Draft,
} from "./api";
import { newAttachmentId, type PendingAttachment } from "../attachments";
import type { useDraft } from "./drafts";

type Choice = "append" | "replace";
type Edit = {
  deferred?: boolean;
  kind: QueueEdit["kind"];
  itemId?: string;
  revision: string;
  actionId: string;
};
type Props = {
  setRestoring: (v: boolean) => void;
  sending: boolean;
  hasPendingSend: () => boolean;
  trusted: boolean;
  view: ControlView;
  page: OutboxView;
  epoch: number;
  refresh: () => void;
  expire: () => void;
  local: ReturnType<typeof useDraft>;
  button: string;
};
const label = (key: string) => i18n.t("mobile.antigravity.outbox." + key);
function marker(key: string): Edit | undefined {
  const value = recall(key);
  try {
    return value ? JSON.parse(value) : undefined;
  } catch {
    return undefined;
  }
}
function validDraft(d?: Draft): d is Draft {
  return (
    typeof d?.text === "string" &&
    Array.isArray(d.objectIds) &&
    d.objectIds.every((id) => typeof id === "string" && id.length > 0)
  );
}

export default function Outbox({
  trusted,
  setRestoring,
  sending,
  hasPendingSend,
  view,
  page,
  epoch,
  refresh,
  expire,
  local,
  button,
}: Props) {
  const { hostId: host, sessionId: sid, binding } = view;
  const key = prefix + JSON.stringify([host, sid, "cli", "outbox", page.viewId]);
  const deferredKey = prefix + JSON.stringify([host, sid, "cli", "deferred", page.viewId]);
  const [pending, setPending] = useState(() => marker(key));
  const [deferred, setDeferred] = useState(() => marker(deferredKey));
  const [data, setData] = useState(page);
  const [busy, setBusy] = useState(false);
  const [question, setQuestion] = useState<{ kind: "takeBack" | "recover"; itemId: string }>();
  const [returned, setReturned] = useState<Draft>();
  const [selected, select] = useState<string>();
  const [jumpStatus, setJumpStatus] = useState<string>();
  const path = view.steerPath;
  const blocked = () =>
    !!currentDecisions(epoch, view).length ||
    readPendingSlot(stopKey(epoch, view))?.state === "applied" ||
    hasPendingSend() ||
    !!recall(key) ||
    !!recall(deferredKey);
  const unresolved = () =>
    currentDecisions(epoch, view).find((a) => a.kind === "steer" || a.kind === "stop");
  useSyncExternalStore(subscribeTurnActions, () => unresolved()?.actionId);
  const conflict = unresolved();
  const held = (itemId: string) => {
    const op = unresolved();
    return op?.kind === "steer" && holdsItem(op.key, itemId);
  };
  const canJump =
    trusted &&
    !busy &&
    !sending &&
    !pending &&
    !deferred &&
    !question &&
    !returned &&
    (path === "native" || path === "afterStop") &&
    stopEnabled(view, "steer") &&
    !blocked();
  useLayoutEffect(() => {
    select(undefined);
    const cancel = () => select(undefined);
    window.addEventListener("blur", cancel);
    document.addEventListener("visibilitychange", cancel);
    return () => {
      window.removeEventListener("blur", cancel);
      document.removeEventListener("visibilitychange", cancel);
    };
  }, [binding, view.turn, view.viewId, path, page.revision, canJump]);
  async function jump() {
    if (!stopEnabled(view, "steer")) {
      select(undefined);
      refresh();
      return;
    }
    if (
      !selected ||
      !canJump ||
      !current() ||
      blocked() ||
      !binding ||
      !view.turn ||
      !path ||
      lock.current ||
      !data.items.some((r) => r.itemId === selected && r.editable && !r.recoverable) ||
      data.revision !== page.revision
    )
      return;
    const req = {
      kind: "steer" as const,
      expectedHostId: host,
      sessionId: sid,
      binding,
      turn: view.turn,
      path,
      itemId: selected,
      revision: page.revision,
      actionId: newActionId(),
    };
    const slot = JSON.stringify([
      epoch,
      host,
      sid,
      view.viewId,
      view.turn,
      "steer",
      path,
      selected,
      page.revision,
      req.actionId,
    ]);
    writePendingSlot(slot, { kind: "steer", path, actionId: req.actionId, state: "unknown" });
    const ctrl = new AbortController();
    lock.current = ctrl;
    setBusy(true);
    select(undefined);
    setJumpStatus("jumpChecking");
    const timer = setTimeout(() => ctrl.abort(), 15000);

    try {
      const r = await sendAgy(req, ctrl.signal);
      if (!ctrl.signal.aborted && ownsReceipt(req, r, epoch, currentPairingEpoch())) {
        reconcileSteer(slot, r);
      }
    } catch (e) {
      if (!ctrl.signal.aborted && revoked(e)) {
        expire();
        return;
      }
    } finally {
      clearTimeout(timer);
      if (lock.current === ctrl) {
        lock.current = null;
        setBusy(false);
      }
    }
    if (alive.current && currentPairingEpoch() === epoch) {
      setJumpStatus(undefined);
      refresh();
    }
  }
  const merging =
    !!selected ||
    !!jumpStatus ||
    !!question ||
    !!returned ||
    (!pending?.deferred && (pending?.kind === "takeBack" || pending?.kind === "recover"));
  useLayoutEffect(() => {
    setRestoring(merging);
    return () => setRestoring(false);
  }, [merging, setRestoring]);
  function chooseItem(kind: "takeBack" | "recover", itemId: string) {
    if (held(itemId) || hasPendingSend() || recall(deferredKey)) return;
    setRestoring(true);
    setQuestion({ kind, itemId });
  }
  const [failed, setFailed] = useState(false);
  const [rejected, setRejected] = useState(false);
  const lock = useRef<AbortController | null>(null);
  const alive = useRef(false);
  const live = useRef<OutboxView | undefined>(page);
  useLayoutEffect(() => {
    live.current = trusted ? page : undefined;
    if (
      data.revision !== page.revision ||
      data.canResume !== page.canResume ||
      data.releaseOnly !== page.releaseOnly ||
      data.paused !== page.paused ||
      data.reason !== page.reason ||
      data.waiting !== page.waiting
    ) {
      setQuestion(undefined);
      setData(page);
    } else if (data.items.length === page.items.length && data.nextCursor !== page.nextCursor) {
      setData(page);
    }
  }, [page, trusted, data]);
  const current = () =>
    !!live.current &&
    alive.current &&
    epoch === currentPairingEpoch() &&
    navigator.onLine &&
    !document.hidden;
  function reloadPage() {
    setData(page);
    setQuestion(undefined);
    refresh();
  }
  function finish() {
    remember(key);
    setPending(undefined);
    setReturned(undefined);
    reloadPage();
  }
  function apply(d: Draft, choice: Choice) {
    const fromDeferred = !!returned && !!deferred && !pending;
    if (!current() || !recall(fromDeferred ? deferredKey : key) || hasPendingSend()) return;
    const merged = restoreDraft(local.snapshot() ?? { text: "", objectIds: [] }, d, choice);
    const items = choice === "replace" ? [] : [...(local.snapshot()?.items ?? [])];
    d.objectIds.forEach((objectId, index) => {
      if (items.some((f) => f.objectId === objectId)) return;
      const f = d.files?.[index];
      const valid =
        f?.objectId === objectId &&
        f.valid === true &&
        typeof f.isImage === "boolean" &&
        typeof f.path === "string" &&
        !!f.path.trim() &&
        Number.isSafeInteger(f.size) &&
        f.size >= 0 &&
        f.size <= 20 * 1024 * 1024;
      const item: PendingAttachment = {
        id: newAttachmentId(),
        objectId,
        name:
          typeof f?.path === "string"
            ? f.path.split(/[\\/]/).pop() || String(index + 1)
            : String(index + 1),
        isImage: valid && f.isImage,
        path: valid ? f.path : undefined,
        status: valid ? "ready" : "failed",
        expiresAt: f?.expiresAt,
      };
      items.push(item);
    });
    local.update(merged.text, undefined, items);
    if (fromDeferred) {
      finishDeferred(key, deferredKey, deferred);
      setDeferred(undefined);
      setReturned(undefined);
    } else finish();
  }
  // 编辑从未决标记恢复时没有原草稿版本，必须再次选择。
  async function run(mode: "post" | "check" | "page" | "merge", op?: Edit, choice?: Choice) {
    if (!current() || lock.current || !binding) return;
    retryRetired(key, deferredKey);
    if (
      mode === "merge" &&
      (hasPendingSend() || recall(key) || marker(deferredKey)?.actionId !== op?.actionId)
    )
      return;
    if (
      mode === "post" &&
      (reservedMarker(key) || recall(key) || live.current?.revision !== op?.revision)
    )
      return;
    if (mode === "post" && op?.itemId) {
      if (
        (op.kind === "takeBack" || op.kind === "recover") &&
        (hasPendingSend() || recall(deferredKey))
      )
        return;
      const currentItem = data.items.find((item) => item.itemId === op.itemId);
      const copy = op.kind === "recover" || op.kind === "discard";
      if (!currentItem || (copy ? !currentItem.recoverable : !currentItem.editable)) return;
    }
    const requested = Date.now();
    const before = local.snapshot();
    const ctrl = new AbortController();
    const valid = () => current() && lock.current === ctrl && !ctrl.signal.aborted;
    lock.current = ctrl;
    setBusy(true);
    setFailed(false);
    setRejected(false);
    const timeout = setTimeout(() => {
      if (lock.current === ctrl) {
        ctrl.abort();
        lock.current = null;
        setBusy(false);
        setFailed(true);
      }
    }, 15000);
    try {
      let result: OutboxView;
      if (mode === "page") {
        if (!data.nextCursor) return;
        result = await getOutbox(host, sid, ctrl.signal, { cursor: data.nextCursor });
        if (!valid() || live.current?.revision !== data.revision) return;
        if (
          result.viewId !== page.viewId ||
          result.hostId !== host ||
          result.sessionId !== sid ||
          result.revision !== page.revision ||
          !validQueuePage(result)
        ) {
          reloadPage();
          return;
        }
        const rows = [...data.items, ...result.items];
        if (new Set(rows.map((row) => row.itemId)).size !== rows.length) {
          reloadPage();
          return;
        }
        setData({ ...data, items: rows, nextCursor: result.nextCursor });
        return;
      }
      if (!op) return;
      if (mode === "post") {
        const req = { expectedHostId: host, sessionId: sid, binding, ...op } as QueueEdit;
        if (actionSizeError(req)) {
          setFailed(true);
          return;
        }
        remember(key, JSON.stringify(op));
        setPending(op);
        setQuestion(undefined);
        result = await editOutbox(req, ctrl.signal);
      } else {
        result = await getOutbox(host, sid, ctrl.signal, { action_id: op.actionId });
      }
      if (!valid() || marker(mode === "merge" ? deferredKey : key)?.actionId !== op.actionId)
        return;
      if (
        result.viewId !== page.viewId ||
        result.hostId !== host ||
        result.sessionId !== sid ||
        result.actionId !== op.actionId ||
        result.kind !== op.kind ||
        result.itemId !== op.itemId ||
        result.revision !== (BigInt(op.revision) + 1n).toString()
      ) {
        setFailed(true);
        return;
      }
      if (op.kind === "takeBack" || op.kind === "recover") {
        if (!validDraft(result.draft)) {
          setFailed(true);
          return;
        }
        if (Array.isArray(result.draft.files))
          result.draft.files = result.draft.files.map((f) => ({
            ...f,
            expiresAt:
              typeof f?.remainingMs === "number"
                ? requested + Math.max(0, Math.min(600000, f.remainingMs))
                : undefined,
          }));
        else result.draft.files = [];
        if (choice && !hasPendingSend() && before === local.snapshot()) apply(result.draft, choice);
        else {
          setReturned(result.draft);
          if (mode === "post") refresh();
        }
      } else finish();
    } catch (error) {
      if (!valid()) return;
      if (revoked(error)) {
        expire();
        return;
      }
      // 冲突也可能来自提交后的复核。只有原动作明确未执行才解除未决状态。
      if (error instanceof ApiError && [403, 404, 409].includes(error.status ?? 0)) {
        if (op && marker(key)?.actionId === op.actionId) {
          try {
            const receipt = await getAgyReceipt(host, sid, op.actionId, ctrl.signal);
            if (!valid() || marker(key)?.actionId !== op.actionId) return;
            if (
              ownsReceipt(
                { expectedHostId: host, sessionId: sid, actionId: op.actionId },
                receipt,
                epoch,
                currentPairingEpoch()
              ) &&
              receipt.state === "notSent"
            ) {
              setRejected(true);
              finish();
              return;
            }
          } catch (checkError) {
            if (!valid()) return;
            if (revoked(checkError)) {
              expire();
              return;
            }
          }
        }
        if (mode !== "check" && mode !== "merge") reloadPage();
      }
      setFailed(true);
    } finally {
      clearTimeout(timeout);
      if (lock.current === ctrl) {
        lock.current = null;
        setBusy(false);
      }
    }
  }
  useLayoutEffect(() => {
    retryRetired(key, deferredKey);
    alive.current = true;

    return () => {
      alive.current = false;
      lock.current?.abort();
      lock.current = null;
    };
  }, [key, deferredKey]);
  const checked = useRef(false);
  useLayoutEffect(() => {
    if (!trusted || checked.current) return;
    const saved = marker(key);
    // 旧版曾将推迟合并放在编辑标记中。迁移时先保存原查询身份，再释放编辑槽。
    const existing = marker(deferredKey);
    if (
      saved &&
      existing &&
      existing.deferred === true &&
      (saved.kind === "takeBack" || saved.kind === "recover") &&
      typeof saved.actionId === "string" &&
      saved.actionId &&
      typeof saved.itemId === "string" &&
      saved.itemId &&
      typeof saved.revision === "string" &&
      /^\d+$/.test(saved.revision) &&
      saved.actionId === existing.actionId &&
      saved.kind === existing.kind &&
      saved.itemId === existing.itemId &&
      saved.revision === existing.revision
    ) {
      releaseEditSlot(key, saved.actionId);
      setPending(undefined);
    } else if (saved?.deferred && !existing) {
      deferMarker(key, deferredKey, saved.actionId, JSON.stringify(saved));
      setDeferred(saved);
      setPending(undefined);
    } else if (saved) void run("check", saved);
    checked.current = true;
    // 只在首次取得可信页时自动核对，失败后由用户按原动作核对。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [trusted, key]);
  if (!trusted || data.revision !== page.revision) return null;
  function post(kind: Edit["kind"], itemId?: string, choice?: Choice) {
    if (jumpStatus || (kind === "resume" && unresolved()) || (itemId && held(itemId))) return;
    void run("post", { kind, itemId, revision: page.revision, actionId: newActionId() }, choice);
  }
  const reserved = reservedMarker(key);
  const options = question || returned || selected;
  // 原恢复请求可能已生效，旧队列快照不能证明它仍处于暂停或待恢复状态。
  const resumePending = pending?.kind === "resume";
  function choose(choice: Choice) {
    if (returned) apply(returned, choice);
    else if (question) post(question.kind, question.itemId, choice);
  }
  return (
    <section
      aria-label={label("title")}
      className="mb-2 max-h-[32dvh] min-w-0 overflow-y-auto [overflow-wrap:anywhere]"
    >
      <div className="flex flex-wrap items-center gap-2">
        <strong>{label(data.paused && !resumePending ? "paused" : "title")}</strong>
        {data.reason && (
          <span>
            {label(
              data.reason === "stopped"
                ? resumePending
                  ? "resumeUnknown"
                  : data.canResume && !data.releaseOnly && !pending && !options && !busy
                    ? "stopped"
                    : "stoppedWaiting"
                : data.reason === "guided"
                  ? "guidedQueue"
                  : data.reason === "notSent"
                    ? "notSent"
                    : "blocked"
            )}
          </span>
        )}
        {data.waiting && <span>{label("waiting")}</span>}
        {rejected && <span role="status">{label("rejected")}</span>}
        {failed && <span role="status">{label("failed")}</span>}
        {pending && !returned && (
          <button
            type="button"
            className={button}
            disabled={busy}
            onClick={() => void run("check", pending)}
          >
            {label("check")}
          </button>
        )}
        {deferred && !pending && !options && (
          <button
            type="button"
            className={button}
            disabled={busy || sending}
            onClick={() => void run("merge", deferred)}
          >
            {label("mergeRecovered")}
          </button>
        )}
        {reserved && !options && <p>{label("mergeFirst")}</p>}
        {!pending && !options && (
          <>
            {!data.paused && (
              <button
                type="button"
                className={button}
                disabled={busy || reserved}
                onClick={() => post("pause")}
              >
                {label("pause")}
              </button>
            )}
            {(data.paused || data.reason || (!data.waiting && data.items.length > 0)) &&
              data.canResume && (
                <button
                  type="button"
                  className={button}
                  disabled={busy || reserved || !!conflict}
                  onClick={() => post("resume")}
                >
                  {label(data.releaseOnly ? "releaseOnly" : "resume")}
                </button>
              )}
          </>
        )}
      </div>
      {conflict && !jumpStatus && (
        <span role="status">
          {label("checkBeforeResume")} <bdi>{conflict.actionId.slice(-8)}</bdi>
        </span>
      )}
      {jumpStatus && <span role="status">{label(jumpStatus)}</span>}
      {selected && canJump ? (
        <div role="group" className="flex flex-wrap gap-2">
          <span className="w-full">
            {label(path === "native" ? "guidePrompt" : "interruptPrompt")}{" "}
            <bdi>
              {data.items.find((i) => i.itemId === selected)?.summary || label("filesOnly")}
            </bdi>
          </span>
          <button className={button} type="button" onClick={() => select(undefined)}>
            {label("cancelJump")}
          </button>
          <button
            className={button}
            type="button"
            onClick={(e) => {
              if (e.detail <= 1) void jump();
            }}
            onKeyDown={(e) => {
              if (e.repeat) e.preventDefault();
            }}
          >
            {label(path === "native" ? "confirmGuide" : "confirmInterrupt")}
          </button>
        </div>
      ) : options ? (
        <div
          role="group"
          aria-label={label("choose")}
          className="flex flex-wrap items-center gap-2"
        >
          <p className="w-full">{label(returned ? "changed" : "choose")}</p>
          <button
            type="button"
            className={button}
            disabled={busy}
            onClick={() => {
              if (returned && pending) {
                // 已取回的原件继续由桌面保存，手机仅保留原查询标识。
                deferMarker(
                  key,
                  deferredKey,
                  pending.actionId,
                  JSON.stringify({ ...pending, deferred: true })
                );
                setDeferred(pending);
                setPending(undefined);
              }
              setQuestion(undefined);
              setReturned(undefined);
            }}
          >
            {label(returned ? "defer" : "cancel")}
          </button>
          <button
            type="button"
            className={button}
            disabled={busy || sending}
            onClick={() => choose("append")}
          >
            {label("append")}
          </button>
          <button
            type="button"
            className={button}
            disabled={busy || sending}
            onClick={() => choose("replace")}
          >
            {label("replace")}
          </button>
        </div>
      ) : (
        !pending && (
          <>
            {data.items.map((row) => (
              <div
                key={row.itemId}
                className="flex flex-wrap items-center gap-2 border-t border-[var(--stroke-subtle)] py-1"
              >
                <span className="min-w-0 flex-auto">
                  {row.recoverable
                    ? label("notSent")
                    : row.editable
                      ? row.summary || label("filesOnly")
                      : label("unavailable")}
                </span>
                {row.editable && !row.recoverable && (
                  <>
                    {canJump && (
                      <button
                        type="button"
                        className={button}
                        onClick={() => {
                          if (!blocked() && current()) {
                            setRestoring(true);
                            select(row.itemId);
                          }
                        }}
                      >
                        {label("jump")}
                      </button>
                    )}
                    <button
                      type="button"
                      className={button}
                      disabled={busy || sending || !!deferred || held(row.itemId)}
                      onClick={() => chooseItem("takeBack", row.itemId)}
                    >
                      {label("takeBack")}
                    </button>
                    <button
                      type="button"
                      className={button}
                      disabled={busy || reserved || held(row.itemId)}
                      onClick={() => post("retract", row.itemId)}
                    >
                      {label("retract")}
                    </button>
                  </>
                )}
                {row.recoverable && !row.editable && (
                  <>
                    <button
                      type="button"
                      className={button}
                      disabled={busy || sending || !!deferred || held(row.itemId)}
                      onClick={() => chooseItem("recover", row.itemId)}
                    >
                      {label("recover")}
                    </button>
                    <button
                      type="button"
                      className={button}
                      disabled={busy || reserved || held(row.itemId)}
                      onClick={() => post("discard", row.itemId)}
                    >
                      {label("discard")}
                    </button>
                  </>
                )}
              </div>
            ))}
            {data.nextCursor && (
              <button
                type="button"
                className={button}
                disabled={busy}
                onClick={() => void run("page")}
              >
                {label("more")}
              </button>
            )}
          </>
        )
      )}
    </section>
  );
}
