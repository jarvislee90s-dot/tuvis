import { useLayoutEffect, useRef, useState } from "react";
import { useTranslation } from "react-i18next";

type Offer = { status: "unsent" | "unknown"; revision: string; expires: number };
type Result =
  | Offer
  | {
      status:
        | "none"
        | "owner_required"
        | "desktop_required"
        | "review_required"
        | "failed"
        | "expired"
        | "more";
    };
type Props = {
  request: (revision?: string) => Promise<unknown>;
  onArchived: () => void;
  mobile?: boolean;
};
function parseReview(value: unknown, started: number): Result {
  if (!value || typeof value !== "object") throw Error("Invalid review");
  const { status, revision } = value as Record<string, unknown>;
  if (
    (status === "unsent" || status === "unknown") &&
    typeof revision === "string" &&
    revision !== "" &&
    revision.trim() === revision &&
    Object.keys(value).length === 2
  ) {
    return { status, revision, expires: started + 60000 };
  }
  if (
    Object.keys(value).length === 1 &&
    (status === "none" ||
      status === "owner_required" ||
      status === "desktop_required" ||
      status === "review_required")
  )
    return { status };
  throw Error("Invalid review");
}

// 父组件按原窗、绑定和权威修订重挂。一次读取只给一次确认机会，不保存修订。
export function OpenCodeArchiveReview({ request, onArchived, mobile = false }: Props) {
  const { t } = useTranslation();
  const label = (key: string) => t("mobile.openCodeNative.archive." + key);
  const [result, setResult] = useState<Result | null>(null);
  const [busy, setBusy] = useState(false);
  const [archived, setArchived] = useState(false);
  const active = useRef(false);
  const pending = useRef(false);
  const offer = useRef<Offer | null>(null);
  useLayoutEffect(() => {
    active.current = true;
    return () => {
      active.current = false;
      offer.current = null;
    };
  }, []);
  useLayoutEffect(() => {
    if (!result || !("revision" in result)) return;
    const timer = setTimeout(
      () => {
        if (offer.current === result) {
          offer.current = null;
          setResult({ status: "expired" });
        }
      },
      Math.max(0, result.expires - Date.now())
    );
    return () => clearTimeout(timer);
  }, [result]);
  const run = async (frozen?: Offer) => {
    if (!active.current || pending.current || (frozen && offer.current !== frozen)) return;
    offer.current = null;
    if (frozen && Date.now() >= frozen.expires) {
      setResult({ status: "expired" });
      return;
    }
    pending.current = true;
    setBusy(true);
    setResult(null);
    setArchived(false);
    try {
      if (frozen) {
        const response = await request(frozen.revision);
        if (!active.current) return;
        if (
          !response ||
          typeof response !== "object" ||
          !("archived" in response) ||
          response.archived !== true ||
          Object.keys(response).length !== 1
        )
          throw Error("Invalid confirmation");
        setArchived(true);
        onArchived();
      }
      const started = Date.now();
      const next = parseReview(await request(), started);
      if (!active.current) return;
      if ("revision" in next) {
        // 成功后仅提示还有下一组，不把下一组确认按钮放到刚点击的位置。
        if (frozen) {
          setResult({ status: "more" });
          return;
        }
        offer.current = next;
      }
      setResult(next);
    } catch {
      if (active.current) setResult({ status: "failed" });
    } finally {
      pending.current = false;
      if (active.current) setBusy(false);
    }
  };
  const button = mobile
    ? "min-h-11 rounded-lg border border-[var(--bd)] bg-[var(--cb)] px-3 text-sm text-[var(--tx)] disabled:opacity-50"
    : "rounded-md border px-3 py-1.5 text-sm hover:bg-muted disabled:opacity-50";
  return (
    <div
      className={
        mobile
          ? "mb-2 space-y-1 rounded-xl border border-[var(--bd)] p-2 text-xs leading-relaxed text-[var(--mut)]"
          : "space-y-2 border-t pt-3 text-sm"
      }
    >
      <button
        type="button"
        data-testid="oc-archive-review"
        className={
          mobile
            ? "min-h-9 text-left text-xs font-medium text-[var(--tx)] underline disabled:opacity-50"
            : button
        }
        disabled={busy}
        onClick={() => void run()}
      >
        {label(busy ? "busy" : "review")}
      </button>
      <div role="status">
        {archived && <p>{label("archived")}</p>}
        {result && "revision" in result && <p className="font-medium">{label("scope")}</p>}
        {result && <p data-testid={"oc-archive-" + result.status}>{label(result.status)}</p>}
        {mobile && result && result.status !== "more" && !("revision" in result) && (
          <p>{label("desktop")}</p>
        )}
      </div>
      {result && "revision" in result && (
        <div className="mt-2 flex flex-wrap gap-3">
          <button
            type="button"
            className={button}
            data-testid="oc-archive-cancel"
            onClick={() => {
              offer.current = null;
              setResult(null);
            }}
          >
            {label("cancel")}
          </button>
          <button
            type="button"
            className={button}
            data-testid="oc-archive-confirm"
            onClick={() => void run(result)}
          >
            {label("confirm")}
          </button>
        </div>
      )}
    </div>
  );
}
