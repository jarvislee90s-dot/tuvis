import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import i18n from "@/i18n";
import { currentConfirmedHostId, restorePairingMarker } from "./api";
import { currentPairingEpoch, subscribePairingEpoch } from "./pairing-epoch";
import { readOpenCodeAction, OPENCODE_ACTION_POST_TIMEOUT_MS } from "./opencodeNativeApi";

type Item = {
  actionId: string;
  rowRevision: string;
  windowLabel: string;
  textSummary: string;
  attachmentCount: number;
};
const actionPattern = /^[a-zA-Z0-9_]+$/;
function parseItems(value: unknown): Item[] {
  const items = (value as { items?: Item[] })?.items;
  const seen = new Set<string>();
  if (!Array.isArray(items) || Object.keys(value as object).length !== 1) throw Error();
  for (const item of items) {
    if (
      typeof item?.actionId !== "string" ||
      Object.keys(item).length !== 5 ||
      !actionPattern.test(item.actionId) ||
      seen.has(item.actionId) ||
      typeof item.rowRevision !== "string" ||
      !item.rowRevision.trim() ||
      typeof item.windowLabel !== "string" ||
      !item.windowLabel.trim() ||
      typeof item.textSummary !== "string" ||
      !Number.isSafeInteger(item.attachmentCount) ||
      item.attachmentCount < 0 ||
      (!item.textSummary && item.attachmentCount === 0)
    )
      throw Error();
    seen.add(item.actionId);
  }
  return items;
}
async function request(url: string, signal: AbortSignal, body?: object) {
  const response = await fetch("/m/api/v1/opencode/outbox/" + url, {
    signal,
    cache: "no-store",
    redirect: "error",
    ...(body
      ? {
          method: "POST",
          headers: { "content-type": "application/json" },
          body: JSON.stringify(body),
        }
      : {}),
  });
  if (
    response.status !== 200 ||
    response.redirected ||
    response.headers.get("cache-control")?.trim().toLowerCase() !== "no-store" ||
    !["0", null].includes(response.headers.get("age"))
  )
    throw Error();
  return response.json();
}
export default function OpenCodeOwnedPending({ hostId }: { hostId: string }) {
  const epoch = useSyncExternalStore(subscribePairingEpoch, currentPairingEpoch);
  const marker = restorePairingMarker();
  if (!marker || currentConfirmedHostId() !== hostId) return null;
  const storageKey = JSON.stringify(["oc-owned", hostId, marker]);
  return (
    <Panel key={JSON.stringify([storageKey, epoch])} {...{ storageKey, hostId, marker, epoch }} />
  );
}
function Panel({
  storageKey,
  hostId,
  marker,
  epoch,
}: {
  storageKey: string;
  hostId: string;
  marker: string;
  epoch: number;
}) {
  const [items, setItems] = useState<Item[] | null>(null);
  const [draft, setDraft] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const [pending, setPending] = useState<string | null>(null);
  const active = useRef<AbortController | null>(null);
  useEffect(
    () => () => {
      active.current?.abort();
      active.current = null;
    },
    []
  );
  const valid = () =>
    currentPairingEpoch() === epoch &&
    currentConfirmedHostId() === hostId &&
    restorePairingMarker() === marker;
  function clear(id: string | null) {
    if (!valid() || !id || sessionStorage.getItem(storageKey) !== id) throw Error();
    sessionStorage.removeItem(storageKey);
    setPending(null);
  }
  async function run(kind: "list" | "withdraw" | "verify", item?: Item) {
    if (active.current || !valid()) return;
    const controller = new AbortController();
    active.current = controller;
    setBusy(true);
    setNotice("");
    const current = () => active.current === controller && valid();
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      const stored = sessionStorage.getItem(storageKey);
      if (stored && actionPattern.test(stored)) {
        setPending(stored);
        if (kind === "withdraw") return;
      }
      if (item) {
        if (draft !== null || pending) return;
        if (
          item.attachmentCount &&
          !window.confirm(
            i18n.t(
              item.textSummary
                ? "mobile.ownedPending.confirmText"
                : "mobile.ownedPending.confirmFiles"
            )
          )
        )
          return;
        if (!valid()) return;
        sessionStorage.setItem(storageKey, item.actionId);
        setPending(item.actionId);
      }
      const operation =
        kind === "list"
          ? request(
              "owned-pending?expected_host_id=" + encodeURIComponent(hostId),
              controller.signal
            )
          : item
            ? request("withdraw-owned", controller.signal, {
                expectedHostId: hostId,
                actionId: item.actionId,
                rowRevision: item.rowRevision,
                confirmAttachments: item.attachmentCount > 0,
              })
            : readOpenCodeAction(pending!, controller.signal);
      const result = await Promise.race([
        operation,
        new Promise<never>((_, reject) => {
          timer = setTimeout(() => {
            controller.abort();
            reject(Error());
          }, OPENCODE_ACTION_POST_TIMEOUT_MS);
        }),
      ]);
      if (!current()) return;
      if (kind === "list") {
        setItems(parseItems(result));
        return;
      }
      const id = item?.actionId ?? pending;
      if (
        result?.actionId !== id ||
        result.state !== "not_sent" ||
        result.reasonCode !== "outbox_retracted" ||
        (item &&
          (Object.keys(result).length !== 4 ||
            typeof result.draftText !== "string" ||
            Boolean(item.textSummary) !== Boolean(result.draftText)))
      )
        throw Error();
      if (item && result.draftText) setDraft(result.draftText);
      setItems((old) => old?.filter((i) => i.actionId !== id) ?? null);
      setNotice(i18n.t(item ? "mobile.ownedPending.done" : "mobile.ownedPending.lost"));
      clear(id);
    } catch {
      if (current()) {
        if (kind === "list") setItems(null);
        setNotice(i18n.t("mobile.ownedPending.failed"));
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
    <section className="mt-4 space-y-2 text-sm">
      <button
        className="ui-button"
        type="button"
        data-testid="oc-owned-open"
        disabled={busy}
        onClick={() => void run("list")}
      >
        {i18n.t("mobile.ownedPending.open")}
      </button>
      {notice && <p role="status">{notice}</p>}
      {pending && !busy && (
        <div className="space-y-2">
          <p>{i18n.t("mobile.ownedPending.unknown")}</p>
          <button
            className="ui-button"
            type="button"
            data-testid="oc-owned-verify"
            onClick={() => void run("verify")}
          >
            {i18n.t("mobile.ownedPending.verify")}
          </button>
          <button
            className="ui-button"
            type="button"
            data-testid="oc-owned-dismiss"
            onClick={() => {
              try {
                clear(pending);
                setItems(null);
                setNotice("");
              } catch {
                setNotice(i18n.t("mobile.ownedPending.failed"));
              }
            }}
          >
            {i18n.t("mobile.ownedPending.dismiss")}
          </button>
        </div>
      )}
      {draft !== null && (
        <div>
          <label>
            {i18n.t("mobile.ownedPending.draft")}
            <textarea
              className="mt-2 block w-full rounded border p-2"
              rows={4}
              data-testid="oc-owned-draft"
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
            />
          </label>
          <button type="button" className="ui-button" onClick={() => setDraft(null)}>
            {i18n.t("mobile.ownedPending.clear")}
          </button>
        </div>
      )}
      {items?.length === 0 && <p>{i18n.t("mobile.ownedPending.empty")}</p>}
      {items?.map((item) => (
        <div
          key={item.actionId}
          data-testid="oc-owned-item"
          className="space-y-1 rounded border p-3"
        >
          <p className="text-xs text-[var(--mut)]">
            {i18n.t("mobile.ownedPending.info", {
              label: item.windowLabel,
              n: item.attachmentCount,
            })}
          </p>
          <p className="break-words">{item.textSummary}</p>
          <button
            className="ui-button"
            type="button"
            data-testid="oc-owned-withdraw"
            disabled={busy || !!pending || draft !== null}
            onClick={() => void run("withdraw", item)}
          >
            {i18n.t(item.textSummary ? "mobile.ownedPending.withdraw" : "mobile.ownedPending.only")}
          </button>
        </div>
      ))}
    </section>
  );
}
