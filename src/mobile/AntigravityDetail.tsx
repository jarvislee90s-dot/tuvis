import { PreviousDecisions } from "./antigravity/PreviousDecisions";
import { clearAgyMarkers } from "./antigravity/markers";
import { clearDrafts } from "./antigravity/drafts";
import { clearPendingDrafts } from "./antigravity/pendingDrafts";
import AppComposer from "./antigravity/AppComposer";
import Composer from "./antigravity/Composer";
import { PendingCard } from "./antigravity/PendingCard";
import { ModePicker } from "./antigravity/ModePicker";
import {
  appReplyEnabled,
  cliIntent,
  decisionEnabled,
  validQueuePage,
  type ControlView,
} from "./antigravity/api";
import { useControlView } from "./antigravity/useControlView";
import { antigravityStatusKey } from "@/lib/antigravityStatus";
import { useCallback, useLayoutEffect, useState, useSyncExternalStore, useRef } from "react";
import { ChevronLeft, ChevronRight, ExternalLink, FolderOpen, LockKeyhole } from "lucide-react";
import { ToolIcon } from "@/components/common/ToolIcon";
import i18n from "@/i18n";
import type { Session } from "@/types/session";
import { ApiError, fetchSessionMessages, type SessionMessagesPage } from "./api";
import { STATUS_DOT_COLOR, toolLabel, statusLabel } from "./board-logic";
import FilePreview from "./FilePreview";
import { collapsedLabel, isProcessFoldable, stableMessageKeys } from "./message-fold";
import { useMessageRenderers } from "./message-render";
import { subscribePairingEpoch, currentPairingEpoch } from "./pairing-epoch";

type Metadata = NonNullable<SessionMessagesPage["antigravity"]>;
// 这里只解释界面为什么没有输入框；是否允许操作仍由服务端视图和票据判定。
function cliSendUnavailableReason(
  detached: boolean,
  error: "expired" | "error" | undefined,
  meta: Metadata | undefined,
  control: ControlView | undefined
) {
  if (
    detached ||
    error === "expired" ||
    meta?.reason === "cli_unavailable" ||
    meta?.reason === "ambiguous_instance"
  )
    return "unverified";
  if (error) return "statusUnavailable";
  if (!meta) return "checking";
  if (meta.pending || control?.pending) return "pending";
  if (meta.reason !== "recorded" || meta.capabilities?.read !== true) return "noTranscript";
  if (control?.phase === "busy") return "busy";
  return "noCapability";
}
function official(meta?: Metadata) {
  const url = meta?.officialUrl;
  return meta?.form === "app" &&
    ["recorded", "no_transcript", "no_completed_steps"].includes(meta.reason) &&
    typeof url === "string" &&
    url.trim() === url &&
    /^https:\/\/antigravity\.google\.com\/r\/[A-Za-z0-9_-]{1,128}$/.test(url)
    ? url
    : undefined;
}
type Props = {
  session: Session;
  expectedHostId?: string;
  onBack: () => void;
  refreshSignal?: number;
  windowDetached?: boolean;
  inWorkspace?: boolean;
};
export default function AntigravityDetail(props: Props) {
  const epoch = useSyncExternalStore(subscribePairingEpoch, currentPairingEpoch);
  const { session, expectedHostId, windowDetached } = props;
  const key = JSON.stringify([
    epoch,
    expectedHostId,
    session.id,
    session.form,
    session.pid,
    session.projectPath,
    windowDetached,
  ]);
  return <Reader key={key} {...props} epoch={epoch} />;
}

function Reader({
  session,
  expectedHostId,
  onBack,
  refreshSignal,
  windowDetached,
  inWorkspace,
  epoch,
}: Props & { epoch: number }) {
  const [page, setPage] = useState<SessionMessagesPage>();
  const [error, setError] = useState<"expired" | "error">();
  const [limit, setLimit] = useState(200);
  const [preview, setPreview] = useState<{ path: string; fragment?: string }>();
  const [blocked, setBlocked] = useState(false);
  const files = new Set(
    page?.files
      ?.map((file) => file.path)
      .filter((path) => typeof path === "string" && path.length > 0)
  );
  const loadingEarlier = useRef(false);
  const area = useRef<HTMLDivElement>(null);
  const position = useRef<{ bottom: boolean; key?: string; offset: number } | null>(null);
  const [awaitingBody, setAwaitingBody] = useState(false);
  const refreshAfterAction = useRef(() => {});
  const refreshNow = useRef(() => {});
  const expire = useRef((_retry?: boolean, _structured?: boolean) => {});
  const onAccessLost = useCallback(
    (status: 403 | 409, structured: boolean) => expire.current(status === 409, structured),
    []
  );
  const previousRefresh = useRef(refreshSignal);
  useLayoutEffect(() => {
    if (previousRefresh.current !== refreshSignal) {
      previousRefresh.current = refreshSignal;
      refreshNow.current();
    }
  }, [refreshSignal]);
  const open = useRef<(url: string) => void>(() => {});
  const { renderBody } = useMessageRenderers({
    files,
    projectPath: session.projectPath,
    openFile: (path, fragment) => setPreview({ path, fragment }),
  });
  useLayoutEffect(() => {
    if (windowDetached || !expectedHostId) return;
    let alive = true;
    let pending: AbortController | undefined;
    let timer: number | undefined;
    function clearContent(reason: "error" | "expired") {
      loadingEarlier.current = false;
      position.current = null;
      setPage(undefined);
      setPreview(undefined);
      setError(reason);
    }
    function cancel() {
      pending?.abort();
      pending = undefined;
      window.clearTimeout(timer);
      closeBlank();
    }
    let blank: Window | null = null;
    let timeout: number | undefined;
    function closeBlank() {
      window.clearTimeout(timeout);
      blank?.close();
      blank = null;
    }
    async function load(target?: string) {
      if (!alive || pending || epoch !== currentPairingEpoch()) return;
      window.clearTimeout(timer);
      const request = new AbortController();
      pending = request;
      const current = () => alive && pending === request && epoch === currentPairingEpoch();
      timeout = window.setTimeout(
        () => {
          if (!current()) return;
          cancel();
          clearContent("error");
          timer = window.setTimeout(refresh, 10000);
        },
        target ? 15000 : 30000
      );
      try {
        const next = await fetchSessionMessages("antigravity", session.id, limit, {
          expectedHostId,
          signal: request.signal,
        });
        if (!current()) return;
        const meta = next.antigravity;
        if (!meta || meta.sessionId !== session.id || meta.form !== session.form)
          throw new ApiError(409, "identity");
        if (meta.reason !== "recorded" || meta.capabilities?.read !== true || !next.messages.length)
          setPreview(undefined);
        // 在替换整页前取当前可见消息，分页等待期间的手动滚动同样生效。
        const el = area.current;
        if (el && el.clientHeight && el.querySelector("[data-msg-key]")) {
          const top = el.getBoundingClientRect().top;
          const anchor = Array.from(el.querySelectorAll<HTMLElement>("[data-msg-key]")).find(
            (node) => node.getBoundingClientRect().bottom > top
          );
          position.current = {
            bottom:
              el.scrollHeight - el.scrollTop - el.clientHeight < 40 && !loadingEarlier.current,
            key: anchor?.dataset.msgKey,
            offset: (anchor?.getBoundingClientRect().top ?? top) - top,
          };
        }
        setPage(next);
        setAwaitingBody(false);
        setError(undefined);
        if (target && blank && !blank.closed && official(meta) === target) {
          const link = blank.document.createElement("a");
          link.href = target;
          link.rel = "noopener noreferrer";
          link.referrerPolicy = "no-referrer";
          link.target = "_self";
          blank.document.body.append(link);
          link.click();
          blank = null;
        }
      } catch (e) {
        const expired = e instanceof ApiError && (e.status === 403 || e.status === 409);
        if (expired && current()) {
          expire.current(e.status === 409 || e.data !== null);
        } else if (expired && blank && alive && epoch === currentPairingEpoch()) {
          // 旧请求不能撤销当前配对，但官方跳转在身份有疑时仍应关闭待导航窗口。
          expire.current(true);
        } else if (current()) clearContent("error");
      } finally {
        if (current()) {
          pending = undefined;
          closeBlank();
          timer = window.setTimeout(refresh, 10000);
        }
      }
    }
    // 在用户手势内同步建立空白页；未验证目标前不交给浏览器导航。
    open.current = (target) => {
      cancel();
      blank = window.open("about:blank", "_blank");
      setBlocked(!blank);
      if (!blank) {
        void load();
        return;
      }
      blank.opener = null;

      void load(target);
    };
    const refresh = () => {
      if (!document.hidden && !blank && navigator.onLine !== false) void load();
    };
    const offline = () => {
      cancel();
      clearContent("error");
    };
    expire.current = (retry, structured) => {
      // 文件接口的结构化身份拒绝使当前目标过期，不代表设备解除配对。
      if (!retry && !structured) {
        clearAgyMarkers();
        clearDrafts();
        clearPendingDrafts();
      }
      cancel();
      clearContent("expired");
      if (retry && session.form === "cli") timer = window.setTimeout(refresh, 10000);
    };
    // 作废先前回合的凭证和在途读取，新正文通过后才能另取 view。
    refreshAfterAction.current = () => {
      setAwaitingBody(true);
      cancel();
      refresh();
    };
    refreshNow.current = refresh;
    window.addEventListener("offline", offline);
    window.addEventListener("online", refresh);
    void load();
    document.addEventListener("visibilitychange", refresh);
    window.addEventListener("focus", refresh);
    return () => {
      alive = false;
      cancel();
      window.removeEventListener("offline", offline);
      window.removeEventListener("online", refresh);
      document.removeEventListener("visibilitychange", refresh);
      window.removeEventListener("focus", refresh);
    };
  }, [session.id, session.form, expectedHostId, limit, epoch, windowDetached]);
  useLayoutEffect(() => {
    const el = area.current;
    if (!el || !page || el.hidden) return;
    loadingEarlier.current = false;
    const saved = position.current;
    if (!saved || saved.bottom) el.scrollTop = el.scrollHeight;
    else if (saved.key) {
      const anchor = Array.from(el.querySelectorAll<HTMLElement>("[data-msg-key]")).find(
        (node) => node.dataset.msgKey === saved.key
      );
      if (anchor)
        el.scrollTop +=
          anchor.getBoundingClientRect().top - el.getBoundingClientRect().top - saved.offset;
    }
  }, [page]);
  const detached = windowDetached || !expectedHostId;
  const meta = detached ? undefined : page?.antigravity;
  const url = official(meta);
  const messages =
    meta?.reason === "recorded" && meta.capabilities?.read === true ? (page?.messages ?? []) : [];
  const keys = stableMessageKeys(messages);
  const reason =
    windowDetached || !expectedHostId
      ? "expired"
      : (error ??
        (meta?.reason === "ambiguous_instance"
          ? "ambiguous_instance"
          : meta?.reason === "cli_unavailable"
            ? "cli_unavailable"
            : meta?.reason === "no_transcript" || meta?.reason === "no_completed_steps"
              ? meta.reason
              : "error"));
  const unknown =
    session.statusUncertain || detached || !!error || meta?.reason === "ambiguous_instance";
  const declaration = meta?.control;
  const cli = session.agentType === "antigravity" && session.form === "cli" && !!expectedHostId;
  const app = session.agentType === "antigravity" && session.form === "app" && !!expectedHostId;
  const cliDeclaration =
    cli &&
    !unknown &&
    meta?.archiveVersion === undefined &&
    (meta?.reason === "recorded" ||
      meta?.reason === "no_transcript" ||
      meta?.reason === "no_completed_steps") &&
    declaration?.hostId === expectedHostId &&
    declaration.sessionId === session.id &&
    declaration.form === "cli" &&
    declaration.phase === "unknown" &&
    declaration.binding === undefined &&
    declaration.reason === "antigravity_read_only" &&
    Array.isArray(declaration.allowed) &&
    declaration.allowed.length === 0;
  const discovered =
    cliDeclaration && meta.reason === "recorded" && meta.capabilities?.read === true;
  const appDiscovered =
    app &&
    !unknown &&
    meta?.archiveVersion === undefined &&
    meta?.reason === "recorded" &&
    meta.capabilities?.read === true &&
    declaration?.hostId === expectedHostId &&
    declaration.sessionId === session.id &&
    declaration.form === "app" &&
    declaration.phase === "unknown" &&
    declaration.binding === undefined &&
    declaration.reason === "antigravity_read_only" &&
    Array.isArray(declaration.allowed) &&
    declaration.allowed.length === 0;
  const revoke = useCallback(() => expire.current(false), []);
  const { control, display } = useControlView(
    !awaitingBody &&
      ((discovered &&
        (session.status === "idle" || session.status === "processing" || meta.pending === true)) ||
        (appDiscovered &&
          (session.status === "idle" || session.status === "processing" || meta.pending === true)))
      ? declaration
      : undefined,
    epoch,
    revoke
  );
  const view =
    cli &&
    !meta?.pending &&
    !control?.pending &&
    (session.status === "idle" || control?.phase === "busy")
      ? control
      : undefined;
  const appView =
    app &&
    !meta?.pending &&
    !control?.pending &&
    (session.status === "idle" || control?.phase === "busy")
      ? control
      : undefined;
  const messageWritable =
    !meta?.pending &&
    !control?.pending &&
    (cliIntent(view) === "send" ||
      (cliIntent(view) === "queue" && validQueuePage(view?.outbox)) ||
      (!!appView && appReplyEnabled(appView)));
  const cliSendReason =
    cli && !messageWritable ? cliSendUnavailableReason(detached, error, meta, control) : undefined;
  const manageOnly =
    discovered && cliIntent(view) === "manageQueue" && validQueuePage(view?.outbox);
  const writable =
    manageOnly || messageWritable || (!unknown && !!control && decisionEnabled(control));
  const activePending = control?.pending && !unknown;
  const observed =
    cliDeclaration &&
    !control?.currentMode &&
    ["plan", "auto", "accept-edits"].includes(declaration?.currentMode ?? "")
      ? declaration?.currentMode
      : undefined;
  const reasonKey = antigravityStatusKey(session);
  const lastActivity = Date.parse(session.lastActivityAt);
  return (
    <section className="flex min-h-0 min-w-0 flex-1 flex-col bg-[var(--surface-conversation)] text-sm text-[var(--tx)]">
      <header className="shrink-0 border-b border-[var(--stroke-subtle)] px-4 pt-2 pb-2">
        <div className="flex min-w-0 items-center gap-2">
          {!inWorkspace && (
            <button
              className="-ml-3 flex size-11 shrink-0 items-center justify-center rounded-full active:bg-[var(--surface-tint)]"
              onClick={onBack}
              aria-label={i18n.t("mobile.antigravity.back")}
            >
              <ChevronLeft size={22} aria-hidden />
            </button>
          )}
          {inWorkspace && <ToolIcon toolId={session.agentType} size={18} className="shrink-0" />}
          <div className="min-w-0 flex-1">
            {!inWorkspace && (
              <span className="flex items-center gap-1.5 text-xs text-[var(--mut)]">
                <ToolIcon toolId={session.agentType} size={15} />
                {toolLabel(session.agentType, session.form)}
              </span>
            )}
            <h1 className="truncate text-base font-semibold">
              {session.title || session.projectName || toolLabel(session.agentType, session.form)}
            </h1>
          </div>
          <span className="flex shrink-0 items-center gap-1.5 text-xs">
            <span
              className={`h-2.5 w-2.5 rounded-full ${unknown ? "bg-[var(--mut)]" : STATUS_DOT_COLOR[activePending ? "waiting" : session.status]}`}
            />
            {unknown
              ? i18n.t("mobile.status.windowUnknown")
              : activePending
                ? i18n.t("mobile.antigravity.pendingCard.active")
                : reasonKey
                  ? i18n.t(reasonKey)
                  : statusLabel(session.status)}
          </span>
        </div>
        <div className="mt-2 flex flex-wrap items-center justify-between gap-x-3 gap-y-1">
          {manageOnly && (
            <p className="text-xs text-[var(--mut)]">{i18n.t("mobile.antigravity.manageOnly")}</p>
          )}
          {!writable && (
            <p className="flex min-w-0 flex-[1_1_13rem] items-start gap-1.5 text-xs leading-relaxed text-[var(--mut)]">
              <LockKeyhole size={13} className="mt-0.5 shrink-0" aria-hidden />
              {i18n.t("mobile.antigravity.readonly")}
            </p>
          )}
          {cliSendReason && (
            <p
              aria-live="polite"
              className="basis-full text-xs leading-relaxed text-[var(--mut)]"
              data-testid="agy-send-unavailable"
              data-reason={cliSendReason}
            >
              {i18n.t(`mobile.antigravity.sendUnavailable.${cliSendReason}`)}
            </p>
          )}
          {url && (
            <button
              className="inline-flex min-h-10 shrink-0 items-center gap-1.5 rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] px-3 text-xs font-medium text-[var(--accent-label)] active:bg-[var(--control-hover)]"
              onClick={() => open.current(url)}
            >
              {i18n.t("mobile.antigravity.official")}
              <ExternalLink size={14} aria-hidden />
            </button>
          )}
        </div>
        {!writable && session.form === "cli" && meta?.form === "cli" && !unknown && (
          <p className="pt-2 text-xs text-[var(--mut)]">{i18n.t("antigravityRemote.cliHint")}</p>
        )}
        {meta?.pending && !unknown && !control?.pending && (
          <p className="pt-2 text-xs font-medium">{i18n.t("mobile.antigravity.pending")}</p>
        )}
        {blocked && url && (
          <p role="alert" className="pt-2 text-xs">
            {i18n.t("mobile.antigravity.blocked")}
          </p>
        )}
      </header>
      {observed && (
        <p className="mx-4 mt-2 text-xs">
          {i18n.t("mobile.antigravity.pendingCard.observed", { mode: observed })}
        </p>
      )}
      {control && !unknown && (
        <PreviousDecisions
          view={control}
          epoch={epoch}
          expire={revoke}
          refresh={() => refreshAfterAction.current()}
        />
      )}
      {cli && display && !unknown && (
        <ModePicker
          renewing={!control}
          view={display}
          epoch={epoch}
          expire={revoke}
          refresh={() => refreshAfterAction.current()}
        />
      )}
      {display?.pending && !unknown && (
        <PendingCard
          renewing={!control}
          view={display}
          pending={display.pending}
          epoch={epoch}
          expire={revoke}
          refresh={() => refreshAfterAction.current()}
        />
      )}
      {preview && messages.length > 0 && (
        <FilePreview
          session={session}
          filePath={preview.path}
          fragment={preview.fragment}
          address={{
            ...preview,
            hostId: expectedHostId,
            sessionId: session.id,
            agentType: session.agentType,
          }}
          mode="fullscreen"
          onAccessLost={onAccessLost}
          onClose={() => setPreview(undefined)}
        />
      )}
      <div
        ref={area}
        hidden={!!preview && messages.length > 0}
        className="min-h-0 min-w-0 flex-1 space-y-4 overflow-y-auto overscroll-contain px-4 pt-3 pb-6"
        data-testid="message-area"
      >
        {messages.length > 0 && files.size > 0 && (
          <details className="group rounded-xl border border-[var(--stroke-subtle)]">
            <summary className="flex min-h-11 cursor-pointer list-none items-center gap-2 px-3 text-[length:var(--read-secondary,13px)]">
              <FolderOpen size={16} className="text-[var(--mut)]" aria-hidden />
              {i18n.t("mobile.detail.filePanel")} ({files.size})
              <ChevronRight
                size={16}
                aria-hidden
                className="ml-auto text-[var(--mut)] group-open:rotate-90"
              />
            </summary>
            {[...files].map((path) => (
              <button
                key={path}
                className="block min-h-11 w-full border-t border-[var(--stroke-subtle)] px-3 py-2 text-left text-xs break-all text-[var(--accent-label)]"
                onClick={() => setPreview({ path })}
              >
                {path}
              </button>
            ))}
          </details>
        )}
        {messages.length > 0 && page?.truncated && limit >= 1000 && (
          <p>{i18n.t("mobile.antigravity.limit")}</p>
        )}
        {!messages.length && (
          <>
            <p
              className="py-4 text-center text-[length:var(--read-secondary,13px)] text-[var(--mut)]"
              role="status"
            >
              {!page && !error && expectedHostId && !windowDetached
                ? i18n.t("mobile.detail.loading")
                : i18n.t(`mobile.antigravity.${reason}`)}
            </p>
            {meta && !error && reason !== "ambiguous_instance" && (
              <div className="space-y-2 [overflow-wrap:anywhere]">
                {(session.projectName || Number.isFinite(lastActivity)) && (
                  <dl className="space-y-2 rounded-xl border border-[var(--stroke-subtle)] p-3 text-xs">
                    {session.projectName && (
                      <div className="flex justify-between gap-4">
                        <dt className="shrink-0 text-[var(--mut)]">
                          {i18n.t("mobile.antigravity.project")}
                        </dt>
                        <dd className="min-w-0 text-right">{session.projectName}</dd>
                      </div>
                    )}
                    {Number.isFinite(lastActivity) && (
                      <div className="flex justify-between gap-4">
                        <dt className="shrink-0 text-[var(--mut)]">
                          {i18n.t("mobile.antigravity.lastActivity")}
                        </dt>
                        <dd className="text-right tabular-nums">
                          {new Date(lastActivity).toLocaleString(i18n.language)}
                        </dd>
                      </div>
                    )}
                  </dl>
                )}
                {session.lastMessage && (
                  <p className="whitespace-pre-wrap">{session.lastMessage}</p>
                )}
              </div>
            )}
          </>
        )}
        {messages.length > 0 && page?.truncated && limit < 1000 && (
          <button
            data-testid="load-more"
            className="mx-auto block min-h-11 px-3 text-[length:var(--read-secondary,13px)] text-[var(--accent-label)]"
            onClick={() => {
              loadingEarlier.current = true;
              setLimit(Math.min(1000, limit + 200));
            }}
          >
            {i18n.t("mobile.detail.loadMore")}
          </button>
        )}
        {messages.map((m, i) => (
          <article
            key={keys[i]}
            data-msg-key={keys[i]}
            data-testid={`msg-${m.seq}`}
            className={`min-w-0 text-[length:var(--read-body,14px)] [overflow-wrap:anywhere] ${m.role === "user" ? "ml-auto w-fit max-w-[85%]" : ""}`}
          >
            <small
              className={`mb-1 block text-xs text-[var(--mut)] ${m.role === "user" ? "text-right" : ""}`}
            >
              {["user", "assistant", "tool", "system"].includes(m.role)
                ? i18n.t(`mobile.antigravity.${m.role}`)
                : m.role}{" "}
              {m.ts != null && new Date(m.ts).toLocaleString()}
            </small>
            {isProcessFoldable(m) ? (
              <details className="group">
                <summary className="fold-row-minimal min-h-10">
                  <ChevronRight size={15} className="shrink-0 group-open:rotate-90" aria-hidden />
                  {collapsedLabel(m)}
                </summary>
                <div className="fold-body-minimal">{renderBody(m)}</div>
              </details>
            ) : m.role === "user" ? (
              <div className="rounded-2xl bg-[var(--user-bubble-bg)] px-3 py-2">
                {renderBody(m)}
              </div>
            ) : (
              renderBody(m)
            )}
          </article>
        ))}
      </div>
      {cli && (
        <Composer
          windowKey={JSON.stringify([
            epoch,
            expectedHostId,
            session.agentType,
            session.form,
            session.id,
            session.pid,
            session.projectPath,
          ])}
          epoch={epoch}
          active={discovered}
          expire={revoke}
          refresh={() => refreshAfterAction.current()}
          view={
            view ?? {
              // 禁写仍需传递当前物理身份，防止空占位回退到前一个窗口的草稿。
              viewId: control?.viewId ?? control?.outbox?.viewId,
              hostId: expectedHostId,
              sessionId: session.id,
              form: "cli",
              phase: "unknown",
              allowed: [],
            }
          }
        />
      )}
      {app && (
        <AppComposer
          windowKey={JSON.stringify([
            epoch,
            expectedHostId,
            session.agentType,
            session.form,
            session.id,
            session.pid,
            session.projectPath,
          ])}
          epoch={epoch}
          active={appDiscovered}
          expire={revoke}
          refresh={() => refreshAfterAction.current()}
          view={
            appView ?? {
              hostId: expectedHostId,
              sessionId: session.id,
              form: "app",
              phase: "unknown",
              allowed: [],
            }
          }
        />
      )}
    </section>
  );
}
