import { useLayoutEffect, useState } from "react";
import i18n from "@/i18n";
import { appReplyEnabled, type ControlView } from "./api";
import { useDraft } from "./drafts";
import { prefix, recall } from "./markers";
import { useAction } from "./useAction";
import { currentPairingEpoch } from "../pairing-epoch";

const EMPTY_OBJECTS: string[] = [];

/**
 * App 形态轻量回复框：
 * - 可信同代只读视图可恢复草稿和原动作核对，提交须当前视图授权；
 * - 严禁附件上传、待发队列、暂停/恢复、停止、插队、模式切换等控件；
 * - 同代由 idle 转为 busy/pending 时保留本地可编辑草稿、禁用提交、不排队、不自动发送。
 */
export default function AppComposer(props: Parameters<typeof AppEditor>[0]) {
  const { view, epoch, windowKey, active = true, recovery } = props;
  const target = JSON.stringify([epoch, windowKey, view.hostId, view.sessionId, "app"]);
  const [observed, setObserved] = useState<{ target: string; id: string }>();
  const validViewId =
    view.form === "app" && typeof view.viewId === "string" && view.viewId.trim()
      ? view.viewId
      : undefined;
  useLayoutEffect(() => {
    if (!active || view.form !== "app") {
      setObserved(undefined);
    } else if (validViewId) {
      setObserved((prev) =>
        prev?.target === target && prev.id === validViewId ? prev : { target, id: validViewId }
      );
    }
  }, [active, view.form, validViewId, target]);
  const physical =
    active && view.form === "app"
      ? (validViewId ?? (observed?.target === target ? observed.id : undefined))
      : undefined;
  // 与 Composer 一致：key 不含 recovery 标记，切换展示模式不卸载在途请求实例。
  const editorPhysical = recovery?.viewId ?? physical;
  if (!editorPhysical) return null;
  return (
    <AppEditor
      key={JSON.stringify([target, editorPhysical])}
      {...props}
      physical={editorPhysical}
      recovery={recovery}
    />
  );
}

function AppEditor({
  physical = "",
  view,
  refresh,
  active = true,
  windowKey,
  epoch = currentPairingEpoch(),
  expire = () => {},
  recovery,
}: {
  physical?: string;
  view: ControlView;
  refresh: () => void;
  active?: boolean;
  windowKey?: string;
  epoch?: number;
  expire?: () => void;
  recovery?: { viewId: string; actionId: string };
}) {
  const [retry, setRetry] = useState(false);
  const [editing, setEditing] = useState(false);
  const local = useDraft(
    windowKey ?? JSON.stringify([epoch, view.hostId, view.sessionId, "app"]),
    physical,
    "app"
  );
  const { draft, update, confirmed } = local;
  const { state, notFound, loading, check, submit, manualConfirm, sizeError } = useAction({
    form: "app",
    viewId: physical,
    queueOnly: false,
    objectIds: EMPTY_OBJECTS,
    host: view.hostId,
    sid: view.sessionId,
    epoch,
    active: active || !!recovery,
    expire,
    refresh,
    confirmed,
    submitted: (id) => update(draft, id),
    invalid: () => {},
  });
  const hasMarker = !!recall(
    prefix + JSON.stringify([view.hostId, view.sessionId, view.form ?? "cli", "send", physical])
  );
  const writable = !recovery && active && view.viewId === physical && appReplyEnabled(view);
  const pending =
    state === "accepted" || state === "unknown" || state === "checking" || state === "observed";
  const editor = writable || editing || !!draft;
  if ((!active && !recovery) || (!editor && !state)) return null;
  const limit =
    new TextEncoder().encode(draft).byteLength > 32768
      ? "textTooLarge"
      : view.binding
        ? sizeError(view.binding, draft)
        : undefined;
  const disabled = pending || loading || !draft.trim() || draft.includes("\0") || !!limit;
  const button =
    "min-h-11 rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] px-3 text-sm text-[var(--accent-label)] disabled:opacity-50";
  const notFoundNotice = notFound ? (
    <p role="alert" data-testid="agy-action-not-found" className="mb-2 text-xs text-[var(--mut)]">
      {i18n.t("mobile.antigravity.actionNotFound")}
    </p>
  ) : null;
  if (recovery) {
    return (
      <footer className="min-w-0 shrink-0 border-t border-[var(--stroke-subtle)] p-3">
        {notFoundNotice}
        <div className="flex flex-wrap items-center gap-2">
          <span role="status">{i18n.t(`mobile.antigravity.delivery.${state ?? "unknown"}`)}</span>
          {loading ? null : (
            <button className={button} onClick={() => void check()}>
              {i18n.t("mobile.antigravity.check")}
            </button>
          )}
          {/* App 历史入口仅 GET 核对，不能经人工核销从此处提交新操作。 */}
        </div>
      </footer>
    );
  }
  return (
    <footer className="min-w-0 shrink-0 border-t border-[var(--stroke-subtle)] p-3">
      {notFoundNotice}
      {(state || hasMarker) && (
        <div className="mb-2 flex flex-wrap items-center gap-2">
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
              data-testid="agy-confirm-observed"
              className={button}
              disabled={loading || notFound}
              onClick={() => void manualConfirm("observed")}
            >
              {i18n.t("mobile.antigravity.manualConfirm")}
            </button>
          )}
          {(active || !!recovery) && state === "unknown" && (
            <button
              data-testid="agy-confirm-not-observed"
              className={button}
              disabled={loading || notFound}
              onClick={() => void manualConfirm("notObserved")}
            >
              {i18n.t("mobile.antigravity.manualNotObserved")}
            </button>
          )}
        </div>
      )}
      {limit && (
        <p role="alert" className="mb-2 text-xs">
          {i18n.t(`mobile.antigravity.${limit}`)}
        </p>
      )}
      <div className="flex min-w-0 items-end gap-2">
        <textarea
          rows={2}
          onFocus={() => setEditing(true)}
          onBlur={() => setEditing(false)}
          className="min-w-0 flex-1 resize-none rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] p-2 text-base"
          aria-label={i18n.t("mobile.antigravity.draft")}
          value={draft}
          onChange={(e) => update(e.target.value)}
        />
        {writable && (state !== "notSent" || retry) && (
          <button
            key={retry ? "retry" : "send"}
            onKeyDown={(event) => {
              if (event.repeat && (event.key === "Enter" || event.key === " "))
                event.preventDefault();
            }}
            className={button}
            disabled={disabled}
            onClick={() => {
              if (disabled || !view.binding) return;
              setRetry(false);
              void submit(view.binding, draft);
            }}
          >
            {i18n.t(retry ? "mobile.antigravity.confirmRetry" : "mobile.antigravity.send")}
          </button>
        )}
      </div>
    </footer>
  );
}
