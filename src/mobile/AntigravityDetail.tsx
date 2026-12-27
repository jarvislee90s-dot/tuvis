import {
  AgyTraceContext,
  createTrace,
  draftTraceReason,
  subscribeTrace,
  traceReport,
  traceVersion,
  type AgyTrace,
} from "./antigravity/trace";
import { CopyButton } from "./CopyableTextBlock";
import { PreviousDecisions } from "./antigravity/PreviousDecisions";
import { clearAgyMarkers, pendingActionFor, subscribeMarkers } from "./antigravity/markers";
import { clearDrafts } from "./antigravity/drafts";
import { clearPendingDrafts } from "./antigravity/pendingDrafts";
import AppComposer from "./antigravity/AppComposer";
import Composer from "./antigravity/Composer";
import { PendingCard } from "./antigravity/PendingCard";
import { ModePicker } from "./antigravity/ModePicker";
import { cliIntent, decisionEnabled, validQueuePage, type ControlView } from "./antigravity/api";
import { useControlView } from "./antigravity/useControlView";
import { fetchAgyOfficial, revoked } from "./antigravity/api";
import { antigravityStatusKey } from "@/lib/antigravityStatus";
import {
  useCallback,
  useEffect,
  useMemo,
  useLayoutEffect,
  useState,
  useSyncExternalStore,
  useRef,
} from "react";
import { ChevronLeft, ChevronRight, ExternalLink, LockKeyhole, PanelLeft, X } from "lucide-react";
import { ToolIcon } from "@/components/common/ToolIcon";
import i18n from "@/i18n";
import type { Session } from "@/types/session";
import {
  ApiError,
  fetchSessionFiles,
  fetchSessionMessages,
  type SessionFileEntry,
  type SessionMessagesPage,
} from "./api";
import { STATUS_DOT_COLOR, toolLabel, statusLabel } from "./board-logic";
import FilePanel, { type FilePanelEntry } from "./FilePanel";
import FilePreview from "./FilePreview";
import PreviewModeSwitcher, { type PreviewMode } from "./PreviewModeSwitcher";
import type { SessionDetailPresentation } from "./SessionDetail";
import WorkspacePanes from "./WorkspacePanes";
import type { WorkspacePatch, WorkspaceState } from "./workspace-state";
import { useViewportKind } from "./useViewportKind";
import { collapsedLabel, isProcessFoldable, stableMessageKeys } from "./message-fold";
import { useMessageActions } from "./MessageActionRow";
import { currentRemotePreferences, subscribeRemotePreferences } from "./remote-preferences";
import { useMessageRenderers } from "./message-render";
import { subscribePairingEpoch, currentPairingEpoch } from "./pairing-epoch";

function TraceCopy({ trace }: { trace: AgyTrace }) {
  useSyncExternalStore(subscribeTrace, traceVersion);
  const report = traceReport(trace);
  const query = report.current;
  return (
    <span className="inline-flex max-h-28 items-center gap-1 overflow-auto">
      <span className="break-words">
        #{report.shortId}{" "}
        {query && (
          <>
            {" "}
            · {query.node} {i18n.t(`mobile.antigravity.traceStatus.${query.status}`)} {query.reason}
          </>
        )}
      </span>
      <CopyButton
        variant="ghost"
        label={i18n.t("mobile.antigravity.copyTrace")}
        context={trace.id.slice(0, 8)}
        text={report.text}
        showOriginalOnFailure
      />
    </span>
  );
}

function TraceBadge({ trace }: { trace: AgyTrace }) {
  const [open, setOpen] = useState(false);
  if (!trace.id) return null;
  return (
    <details className="min-w-0 text-xs text-[var(--mut)]" data-testid="agy-trace" open={open}>
      <summary
        className="cursor-pointer py-2"
        onClick={(event) => {
          event.preventDefault();
          setOpen((value) => !value);
        }}
      >
        {i18n.t("mobile.antigravity.traceDetails")}
      </summary>
      {open && <TraceCopy trace={trace} />}
    </details>
  );
}

type Metadata = NonNullable<SessionMessagesPage["antigravity"]>;
// 只解释当前阻断。已核验的控制响应优先，正文解释不授予任何操作。
type ReadFailure = "offline" | "unavailable" | "request_failed" | "request_timeout";
function clearOfficialLinks() {
  try {
    for (const key of Object.keys(sessionStorage))
      if (key.startsWith("tuvis.agy.official.")) sessionStorage.removeItem(key);
  } catch {
    /* 存储不可用时仍需由主机复核 */
  }
}
subscribePairingEpoch(clearOfficialLinks);
function clearPairingData() {
  clearOfficialLinks();
  clearAgyMarkers();
  clearDrafts();
  clearPendingDrafts();
}

function cliSendUnavailableReason(
  detached: boolean,
  error: "expired" | "error" | undefined,
  meta: Metadata | undefined,
  control: ControlView | undefined,
  failure?: ReadFailure | "invalid_response",
  uncertain?: boolean,
  checking?: boolean,
  focusRequired?: boolean
) {
  if (detached || error === "expired" || meta?.reason === "ambiguous_instance") return "unverified";
  if (failure) return failure;
  const explanation = (control ? control.operationStatus : meta?.operationStatus)?.send;
  if (
    explanation &&
    explanation.reasonCode !== "ready" &&
    explanation.reasonCode !== "check_required"
  )
    return explanation.reasonCode;
  if (uncertain) return "turn_unknown";
  if (checking && !control) return "checking";
  if (focusRequired && !control) return "focus_required";
  if (meta?.reason === "cli_unavailable") return "unverified";
  if (error) return "statusUnavailable";
  if (!meta) return "checking";
  if (meta.pending || control?.pending) return "pending";
  if (meta.reason !== "recorded" || meta.capabilities?.read !== true) return "noTranscript";
  if (control?.phase === "busy") return "busy";
  return "noCapability";
}
function validOfficialUrl(url: unknown) {
  return (
    typeof url === "string" &&
    url.trim() === url &&
    /^https:\/\/antigravity\.google\.com\/r\/[A-Za-z0-9_-]{1,128}$/.test(url)
  );
}
function official(meta?: Metadata) {
  // 持久网页入口：当前主机已保存的官方地址对所有可访问的 App 会话生效；
  // 不依赖实例唯一/存活/正文可读，CLI 永不展示。
  return meta?.form === "app" && validOfficialUrl(meta.officialUrl) ? meta.officialUrl : undefined;
}

function normalizeFiles(files?: SessionFileEntry[]): FilePanelEntry[] {
  return (files ?? [])
    .filter((file) => typeof file?.path === "string" && file.path.length > 0)
    .map((file, index) => ({
      path: file.path,
      ...(file.fileKey ? { fileKey: file.fileKey } : {}),
      lastSeq: typeof file.lastSeq === "number" ? file.lastSeq : index,
      lastTs: file.lastTs === undefined ? null : file.lastTs,
      hits: typeof file.hits === "number" ? file.hits : 1,
      modified: !!file.modified,
      ...(file.origin ? { origin: file.origin } : {}),
    }));
}
type Props = {
  session: Session;
  expectedHostId?: string;
  onBack: () => void;
  refreshSignal?: number;
  windowDetached?: boolean;
  inWorkspace?: boolean;
  presentation?: SessionDetailPresentation;
  onRequestDetail?: () => void;
  onRequestConversation?: () => void;
  onHideDetail?: () => void;
  workspace?: WorkspaceState;
  onWorkspaceChange?: (patch: WorkspacePatch) => void;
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
  presentation,
  onRequestDetail,
  onHideDetail,
  workspace,
  onWorkspaceChange,
  epoch,
}: Props & { epoch: number }) {
  // 详情与其读取编号一同提交。显式刷新可能在上一份响应到达前就已换号。
  const [loaded, setLoaded] = useState<{
    page: SessionMessagesPage;
    trace: AgyTrace;
    snapshot: AgyTrace;
  }>();
  const page = loaded?.page;
  // 503 保留正文的分支在 effect 闭包内执行，必须读最新页面而不是首次渲染的旧值。
  const pageRef = useRef<SessionMessagesPage | undefined>(undefined);
  // 主机级 App 官方入口：App 退出/实例歧义/会话不可读时仍保留（本机缓存 + 主机级查询）。
  const [officialUrl, setOfficialUrl] = useState<string | undefined>(() => {
    if (typeof window === "undefined" || !expectedHostId) return undefined;
    try {
      const cached = sessionStorage.getItem(`tuvis.agy.official.${expectedHostId}`);
      return validOfficialUrl(cached) ? (cached ?? undefined) : undefined;
    } catch {
      return undefined;
    }
  });
  const [accessRevoked, setAccessRevoked] = useState(false);
  const [readFailure, setReadFailure] = useState<ReadFailure>();
  const [error, setError] = useState<"expired" | "error">();
  const [limit, setLimit] = useState(200);
  const [preview, setPreview] = useState<{
    path: string;
    fragment?: string;
    backToList?: boolean;
  }>();
  const [blocked, setBlocked] = useState(false);
  const viewportKind = useViewportKind();
  const [filePanelOpen, setFilePanelOpen] = useState(false);
  const [fileScope, setFileScope] = useState(200);
  const [pageFiles, setPageFiles] = useState<FilePanelEntry[]>(() => normalizeFiles(page?.files));
  const [scopedFiles, setScopedFiles] = useState<FilePanelEntry[] | null>(null);
  const [pageTruncated, setPageTruncated] = useState(false);
  const [scopedTruncated, setScopedTruncated] = useState(false);
  const [fileLoading, setFileLoading] = useState(false);
  const [fileLoadError, setFileLoadError] = useState(false);
  const [pageLoadedLimit, setPageLoadedLimit] = useState(0);
  const [pageLoaded, setPageLoaded] = useState(false);
  const [pageReadable, setPageReadable] = useState(true);
  const pageLoadedRef = useRef(false);
  const pageLoadedLimitRef = useRef(0);
  const fileRequestSeq = useRef(0);
  const readableRef = useRef(true);
  // 正文与文件列表共用失权代际：任何失权递增后，失权前发出的响应都不得恢复缓存。
  const accessSeq = useRef(0);
  useEffect(() => {
    pageLoadedRef.current = pageLoaded;
    pageLoadedLimitRef.current = pageLoadedLimit;
    readableRef.current = pageReadable;
    pageRef.current = page;
  }, [pageLoaded, pageLoadedLimit, pageReadable, page]);
  const [previewMode, setPreviewMode] = useState<PreviewMode>("fullscreen");
  const [previewSeq, setPreviewSeq] = useState(0);
  // 工作区外壳：复用通用分栏比例与可拖动分隔条（与 SessionDetail 同口径）。
  const [fileRatioH, setFileRatioH] = useState(() => workspace?.fileRatioH ?? 0.5);
  // 工作区状态从上层异步更新时同步比例，避免外部变化后本地值长期漂移。
  useEffect(() => {
    if (typeof workspace?.fileRatioH === "number") setFileRatioH(workspace.fileRatioH);
  }, [workspace?.fileRatioH]);
  const changeRatio = useCallback(
    (next: number) => {
      setFileRatioH(next);
      onWorkspaceChange?.({ fileRatioH: next });
    },
    [onWorkspaceChange]
  );
  // 200 档只用初始 200 响应返回的文件集与截断值；正文翻页（limit 增大）不覆盖它。
  const fileEntries = fileScope === 200 ? pageFiles : (scopedFiles ?? []);
  const files = new Set(fileEntries.map((file) => file.path));
  const defaultPreviewMode = useCallback((): PreviewMode => {
    let wide: boolean;
    try {
      wide = window.matchMedia?.("(min-width: 768px)")?.matches ?? false;
    } catch {
      wide = false;
    }
    return viewportKind === "landscape" || wide ? "split-h" : "fullscreen";
  }, [viewportKind]);
  // 工作区外壳：通用外壳固定左右并排（与 SessionDetail 同口径），不再用独立三态切换器。
  const effectivePreviewMode: PreviewMode = presentation !== undefined ? "split-h" : previewMode;
  const loadingEarlier = useRef(false);
  const area = useRef<HTMLDivElement>(null);
  const position = useRef<{ bottom: boolean; key?: string; offset: number } | null>(null);
  const [awaitingBody, setAwaitingBody] = useState(false);
  const [controlRefresh, setControlRefresh] = useState(0);
  const [trace, setTrace] = useState(createTrace);
  const traceRef = useRef(trace);
  const renewTrace = useCallback(() => {
    traceRef.current = createTrace();
    setTrace(traceRef.current);
  }, []);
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
      renewTrace();
      refreshNow.current();
    }
  }, [refreshSignal, renewTrace]);
  const open = useRef<(url: string) => boolean>(() => false);
  // 主机级官方入口跳转：不依赖会话正文加载；在线以 /antigravity/official 为准。
  const openOfficialRef = useRef<() => void>(() => {});
  // 正文、后台主机查询和手动外跳共用一个次序，迟到响应既不导航也不回填缓存。
  const officialGeneration = useRef(0);
  const [officialRefresh, setOfficialRefresh] = useState(0);
  const saveOfficial = useCallback(
    (url?: string) => {
      if (!expectedHostId) return;
      setOfficialUrl(url);
      try {
        const key = `tuvis.agy.official.${expectedHostId}`;
        if (url) sessionStorage.setItem(key, url);
        else sessionStorage.removeItem(key);
      } catch {
        /* 存储不可用不影响本页已核实地址 */
      }
    },
    [expectedHostId]
  );
  const officialRequest = useRef<AbortController | null>(null);
  const officialPopRef = useRef<Window | null>(null);
  const openPreview = useCallback(
    (path: string, fragment?: string) => {
      onRequestDetail?.();
      setPreviewMode(defaultPreviewMode());
      setPreviewSeq((n) => n + 1);
      setPreview({ path, fragment, backToList: false });
    },
    [defaultPreviewMode, onRequestDetail]
  );
  const { renderBody } = useMessageRenderers({
    separateMessageActions: true,
    files,
    projectPath: session.projectPath,
    openFile: openPreview,
  });
  useLayoutEffect(() => {
    if (!expectedHostId || accessRevoked) return;
    let alive = true;
    let pending: AbortController | undefined;
    let queuedRefresh: AgyTrace | undefined;
    let timer: number | undefined;
    // 待导航空白页与其所属请求绑定：跨代迟到请求不得关闭/清掉新请求的窗口与超时。
    let blankOwner: AbortController | undefined;
    let blankTimeout: number | undefined;
    function clearContent(reason: "error" | "expired") {
      loadingEarlier.current = false;
      fileRequestSeq.current += 1;
      accessSeq.current += 1;
      setPageReadable(false);
      position.current = null;
      setLoaded(undefined);
      setPreview(undefined);
      setFilePanelOpen(false);
      setPageFiles([]);
      setScopedFiles(null);
      setPageTruncated(false);
      setScopedTruncated(false);
      setPageLoadedLimit(0);
      setFileLoadError(false);
      setError(reason);
    }
    function temporaryFailure(reason: ReadFailure) {
      if (session.form === "cli" && pageRef.current && readableRef.current) {
        // 只沿用本页已核实的阅读范围，直到重新读取成功前撤销控制资格。
        setReadFailure(reason);
        return;
      }
      clearContent("error");
    }
    function cancel(keepRefresh = false) {
      if (!keepRefresh) {
        queuedRefresh?.skip("B1.02", "cancelled");
        queuedRefresh = undefined;
      }
      pending?.abort();
      pending = undefined;
      window.clearTimeout(timer);
      officialRequest.current?.abort();
      if (officialPopRef.current && !officialPopRef.current.closed) {
        officialPopRef.current.close();
      }
      officialPopRef.current = null;
      closeBlank();
    }
    let blank: Window | null = null;
    function closeBlank(owner?: AbortController) {
      // 指定 owner 时仅关闭该请求拥有的空白页与超时；无归属（普通刷新）仍清理自身超时。
      if (owner && blankOwner && blankOwner !== owner) return;
      window.clearTimeout(blankTimeout);
      blankTimeout = undefined;
      blank?.close();
      blank = null;
      blankOwner = undefined;
    }
    function scheduleNext() {
      if (queuedRefresh) {
        const queued = queuedRefresh;
        queuedRefresh = undefined;
        if (!document.hidden && !blank && navigator.onLine !== false) {
          void load(undefined, queued);
          return;
        }
        queued.skip("B1.02", navigator.onLine === false ? "offline" : "hidden");
      }
      timer = window.setTimeout(refresh, 10000);
    }
    async function load(target?: string, owner = traceRef.current) {
      if (!alive || pending || epoch !== currentPairingEpoch()) return;
      window.clearTimeout(timer);
      const request = new AbortController();
      pending = request;
      const snapshot = owner.begin("B1.02");
      request.signal.addEventListener("abort", () => snapshot.drop("response_stale"), {
        once: true,
      });
      if (target && blank) blankOwner = request;
      const accessAtStart = accessSeq.current;
      const generation = session.form === "app" ? ++officialGeneration.current : undefined;
      const mine = () => alive && pending === request && epoch === currentPairingEpoch();
      const current = () => mine() && accessSeq.current === accessAtStart;
      blankTimeout = window.setTimeout(
        () => {
          if (!mine()) return;
          snapshot.timeout("request_timeout");
          cancel(true);
          // 超时按请求所有权清理并续排轮询；仅同代请求改写当前页面。
          if (accessSeq.current === accessAtStart) temporaryFailure("request_timeout");
          scheduleNext();
        },
        target ? 15000 : 30000
      );
      try {
        const next = await fetchSessionMessages("antigravity", session.id, limit, {
          expectedHostId,
          agyTrace: snapshot.context(),
          signal: request.signal,
        });
        if (!current()) return snapshot.drop("response_stale");
        const meta = next.antigravity;
        if (!meta || meta.sessionId !== session.id || meta.form !== session.form)
          throw new ApiError(409, "identity");
        const readable =
          meta.reason === "recorded" && meta.capabilities?.read === true && !!next.messages.length;
        setPageReadable(readable);
        readableRef.current = readable;
        if (!readable) {
          // 读取资格丢失/目标不可读：清空各档文件缓存并作废在途文件响应。
          fileRequestSeq.current += 1;
          accessSeq.current += 1;
          setPreview(undefined);
          setPageFiles([]);
          setPageTruncated(false);
          setPageLoadedLimit(0);
          setScopedFiles(null);
          setScopedTruncated(false);
          setFileLoadError(false);
          setFileLoading(false);
        }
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
        // 仅初始 200 档的响应定义文件首档；正文翻页不得覆盖或扩张 200 档。
        if (limit === 200 && readable) {
          if (Array.isArray(next.files)) {
            setPageFiles(normalizeFiles(next.files));
            setPageTruncated(next.truncated === true);
          }
          setPageLoadedLimit(200);
        }
        snapshot.end("ok", null, "B1.03");
        setReadFailure(undefined);
        setLoaded({ page: next, trace: owner, snapshot: snapshot.context() });
        setPageLoaded(true);
        setAwaitingBody(false);
        setError(undefined);
        if (generation === officialGeneration.current) {
          const link = snapshot.context().begin("B2.01");
          const address = official(meta);
          saveOfficial(address);
          if (address) link.end();
          else link.end("blocked", meta.officialUrl ? "link_invalid" : "link_empty");
        }
        if (
          generation === officialGeneration.current &&
          target &&
          blank &&
          !blank.closed &&
          official(meta) === target &&
          readable &&
          meta.reason === "recorded" &&
          meta.capabilities?.read === true
        ) {
          const link = blank.document.createElement("a");
          link.href = target;
          link.rel = "noopener noreferrer";
          link.referrerPolicy = "no-referrer";
          link.target = "_self";
          blank.document.body.append(link);
          link.click();
          blank = null;
          blankOwner = undefined;
        }
      } catch (e) {
        snapshot.end("failed", "request_failed");
        // 共享服务/看板短暂不可用（503）：保留已核实内容，不当作目标丢失清空。
        if (e instanceof ApiError && e.status === 503 && pageRef.current) {
          if (current() && session.form === "cli") setReadFailure("unavailable");
          return;
        }
        const expired = e instanceof ApiError && (e.status === 403 || e.status === 409);
        if (expired && mine() && accessSeq.current === accessAtStart) {
          expire.current(e.status === 409, e.status === 403 && e.data !== null);
        } else if (
          expired &&
          blank &&
          alive &&
          epoch === currentPairingEpoch() &&
          accessSeq.current === accessAtStart
        ) {
          // 同代旧请求的 403/409 仍按身份疑点撤销当前详情并关闭待导航窗口；
          // 已失权换代（accessSeq 变化）的迟到请求只关闭自己拥有的空白页。
          expire.current(true);
        } else if (expired && alive && epoch === currentPairingEpoch()) {
          closeBlank(request);
          if (generation === officialGeneration.current) saveOfficial();
        } else if (current()) {
          if (e instanceof ApiError && e.status === null) temporaryFailure("request_failed");
          else clearContent("error");
        }
      } finally {
        if (mine()) {
          pending = undefined;
          closeBlank(request);
          scheduleNext();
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
        return false;
      }
      blank.opener = null;
      // load 会在创建请求后绑定 owner。
      void load(target);
      return true;
    };
    const refresh = () => {
      if (!document.hidden && !blank && navigator.onLine !== false) void load();
    };
    const offline = () => {
      cancel();
      temporaryFailure("offline");
    };
    expire.current = (retry, structured) => {
      // 文件接口的结构化身份拒绝使当前目标过期，不代表设备解除配对。
      if (!retry && !structured) {
        setAccessRevoked(true);
        clearPairingData();
      }
      if (session.form === "app") {
        officialGeneration.current++;
        saveOfficial();
        // 每次正文失效都重查主机入口，包括连续同一错误。撤权不再重查。
        if (retry || structured) setOfficialRefresh((n) => n + 1);
      }
      cancel();
      clearContent("expired");
      if (retry && !windowDetached && session.form === "cli")
        timer = window.setTimeout(refresh, 10000);
    };
    // 已退出窗口仍有原动作的只读查询，必须先安装与在场窗口相同的拒绝处理。
    if (windowDetached)
      return () => {
        alive = false;
        cancel();
      };
    // 作废先前回合的凭证和在途读取，新正文通过后才能另取 view。
    refreshAfterAction.current = () => {
      setAwaitingBody(true);
      renewTrace();
      cancel();
      refresh();
      // 人工确认/动作结算后的显式刷新走控制视图同一调度器（不中止在途核验）。
      setControlRefresh((n) => n + 1);
    };
    refreshNow.current = () => {
      if (document.hidden || blank || navigator.onLine === false) {
        traceRef.current.skip("B1.02", navigator.onLine === false ? "offline" : "hidden");
      } else if (pending) {
        // 不撤销正在进行的正文或资格请求。只保留最新一次显式刷新的读取意图。
        queuedRefresh?.skip("B1.02", "refresh_coalesced");
        queuedRefresh = traceRef.current;
      } else {
        refresh();
      }
    };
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
  }, [
    session.id,
    session.form,
    expectedHostId,
    limit,
    epoch,
    windowDetached,
    renewTrace,
    accessRevoked,
    saveOfficial,
  ]);
  useLayoutEffect(() => {
    const el = area.current;
    if (!el || !page || el.hidden) return;
    loaded?.snapshot.begin("B1.03").end();
    // 仅证明本页回答已挂到 DOM。历史页、真实屏面与原动作送达另行核对。
    if (el.querySelector("[data-agy-answer]")) loaded?.snapshot.begin("D2.02").end();
    else loaded?.snapshot.skip("D2.02", "no_observation");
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
  }, [page, loaded]);
  // 追溯档位（200/500/1000）：仅切档时按通用文件池重拉；默认 200 直接用正文页
  // 返回的完整文件元数据，避免首帧空表与多余请求。
  useLayoutEffect(() => {
    if (windowDetached || !expectedHostId) {
      setFileLoading(false);
      return;
    }
    if (!filePanelOpen && !preview) {
      setFileLoading(false);
      return;
    }
    if (!pageReadable || !readableRef.current) {
      setFileLoading(false);
      return;
    }
    // 初始正文页未返回前不额外请求 200 文件档，避免抢占正文响应顺序。
    if (fileScope === 200 && (pageLoadedLimitRef.current === 200 || !pageLoadedRef.current)) {
      setFileLoading(false);
      return;
    }
    const fetchScope = fileScope;
    let alive = true;
    const epochNow = epoch;
    const accessAtStart = accessSeq.current;
    const requestSeq = ++fileRequestSeq.current;
    setFileLoading(true);
    setFileLoadError(false);
    if (fetchScope !== 200) {
      setScopedFiles(null);
      setScopedTruncated(false);
    }
    fetchSessionFiles("antigravity", session.id, fetchScope, { expectedHostId })
      .then((result) => {
        if (
          !alive ||
          requestSeq !== fileRequestSeq.current ||
          epochNow !== currentPairingEpoch() ||
          !readableRef.current ||
          accessSeq.current !== accessAtStart
        )
          return;
        if (result.unreadable) {
          // 文件接口明确报告当前会话不可读：与正文失权同语义，清空全档缓存并作废在途请求。
          fileRequestSeq.current += 1;
          accessSeq.current += 1;
          readableRef.current = false;
          setPageReadable(false);
          setPreview(undefined);
          setPageFiles([]);
          setPageTruncated(false);
          setPageLoadedLimit(0);
          setScopedFiles(null);
          setScopedTruncated(false);
          setFileLoadError(false);
          setFileLoading(false);
          return;
        }
        if (result.degraded) {
          // 普通网络/服务失败：保留已加载的 200 缓存，仅标记当前档位失败。
          setFileLoadError(true);
          if (fetchScope !== 200) {
            setScopedFiles(null);
            setScopedTruncated(false);
          }
          return;
        }
        if (fetchScope === 200) {
          setPageFiles(normalizeFiles(result.files));
          setPageTruncated(result.truncated);
          setPageLoadedLimit(200);
        } else {
          setScopedFiles(normalizeFiles(result.files));
          setScopedTruncated(result.truncated);
        }
        setFileLoadError(false);
      })
      .catch((e) => {
        if (!alive || requestSeq !== fileRequestSeq.current || epochNow !== currentPairingEpoch())
          return;
        setFileLoadError(true);
        if (e instanceof ApiError && (e.status === 403 || e.status === 409)) {
          accessSeq.current += 1;
          fileRequestSeq.current += 1;
          setScopedFiles(null);
          setPageFiles([]);
          setPageTruncated(false);
          setScopedTruncated(false);
          setPageLoadedLimit(0);
          setPreview(undefined);
          onAccessLost(e.status, e.data !== null);
        }
      })
      .finally(() => {
        if (alive && requestSeq === fileRequestSeq.current && epochNow === currentPairingEpoch())
          setFileLoading(false);
      });
    return () => {
      alive = false;
    };
  }, [
    fileScope,
    filePanelOpen,
    preview,
    pageReadable,
    session.id,
    expectedHostId,
    epoch,
    windowDetached,
    onAccessLost,
  ]);
  const changeFileScope = useCallback((next: number) => {
    // 切档立即重置旧档位结果，截断提示按当前档位独立取值。
    setScopedFiles(null);
    setScopedTruncated(false);
    setFileLoadError(false);
    setFileScope(next);
  }, []);
  const shellMode = presentation !== undefined;
  const toggleSheet = useCallback(() => {
    if (filePanelOpen || preview) {
      setFilePanelOpen(false);
      setPreview(undefined);
      if (shellMode) onHideDetail?.();
      return;
    }
    setPreviewMode(defaultPreviewMode());
    setFilePanelOpen(true);
    if (shellMode) onRequestDetail?.();
  }, [filePanelOpen, preview, defaultPreviewMode, shellMode, onHideDetail, onRequestDetail]);
  const closeSheet = useCallback(() => {
    setFilePanelOpen(false);
    setPreview(undefined);
    if (shellMode) onHideDetail?.();
  }, [shellMode, onHideDetail]);
  const openFromList = useCallback((path: string) => {
    setPreviewSeq((n) => n + 1);
    setPreview({ path, backToList: true });
  }, []);
  // 工作区外壳：丙可见时默认展示文件看板（与 SessionDetail 同语义，不算用户手动选择）。
  useEffect(() => {
    if (!shellMode || !presentation?.detail) return;
    if (filePanelOpen || preview) return;
    setFilePanelOpen(true);
  }, [shellMode, presentation?.detail, filePanelOpen, preview]);
  const detached = windowDetached || !expectedHostId;
  const meta = detached ? undefined : page?.antigravity;
  // App 官方入口是主机级持久地址：会话已退出、实例歧义或正文不可读时仍保留。
  useEffect(() => {
    if (session.form !== "app" || !expectedHostId) {
      setOfficialUrl(undefined);
      return;
    }
    if (accessRevoked || (!windowDetached && !error)) return;
    // 换窗、重新聚焦或网络恢复都要复核主机入口，缓存不能掩盖移除和撤权。
    let alive = true;
    let controller: AbortController | undefined;
    const verify = () => {
      controller?.abort();
      const next = new AbortController();
      const generation = ++officialGeneration.current;
      controller = next;
      void fetchAgyOfficial(expectedHostId, next.signal, traceRef.current)
        .then((result) => {
          if (
            !alive ||
            next.signal.aborted ||
            epoch !== currentPairingEpoch() ||
            generation !== officialGeneration.current
          )
            return;
          const nextUrl =
            result?.hostId === expectedHostId && validOfficialUrl(result.officialUrl)
              ? result.officialUrl
              : undefined;
          saveOfficial(nextUrl);
        })
        .catch((e: unknown) => {
          if (
            !alive ||
            next.signal.aborted ||
            epoch !== currentPairingEpoch() ||
            generation !== officialGeneration.current
          )
            return;
          if (e instanceof ApiError && (e.status === 403 || e.status === 409)) {
            saveOfficial();
            if (revoked(e)) expire.current();
          }
        });
    };
    verify();
    // 在场页由正文刷新触发重查，退出页无正文加载器，单独监听恢复。
    if (windowDetached) {
      window.addEventListener("focus", verify);
      window.addEventListener("online", verify);
      refreshNow.current = verify;
    }
    return () => {
      alive = false;
      controller?.abort();
      window.removeEventListener("focus", verify);
      window.removeEventListener("online", verify);
      if (refreshNow.current === verify) refreshNow.current = () => {};
    };
  }, [
    session.form,
    expectedHostId,
    windowDetached,
    error,
    epoch,
    accessRevoked,
    officialRefresh,
    saveOfficial,
  ]);
  const url = session.form === "app" && !accessRevoked ? officialUrl : undefined;
  const bodyReadable = !detached && !error && !!page && pageReadable;
  useEffect(() => {
    openOfficialRef.current = () => {
      if (!expectedHostId) return;
      const click = traceRef.current.begin("B2.02");
      // 仅可信可读正文页且已有地址时沿用原路径（点开时经正文请求重验，保持替换目标不跳转保护）；
      // 正文不可读/歧义/退出/失败等其他情况走主机级接口。
      if (url && bodyReadable) {
        click.end(open.current(url) ? "unknown" : "blocked");
        return;
      }
      officialRequest.current?.abort();
      officialPopRef.current?.close();
      const controller = new AbortController();
      const generation = ++officialGeneration.current;
      officialRequest.current = controller;
      const blank = window.open("about:blank", "_blank");
      click.end(blank ? "unknown" : "blocked");
      officialPopRef.current = blank;
      setBlocked(!blank);
      if (blank) blank.opener = null;
      const close = () => {
        if (!blank || blank.closed) return;
        blank.close();
        if (officialPopRef.current === blank) officialPopRef.current = null;
      };
      const navigate = (target: string) => {
        if (!blank || blank.closed) return;
        const link = blank.document.createElement("a");
        link.href = target;
        link.rel = "noopener noreferrer";
        link.referrerPolicy = "no-referrer";
        link.target = "_self";
        blank.document.body.append(link);
        link.click();
        // 导航成功后移交窗口所有权：后续替换/卸载不得关闭已打开的官方页。
        if (officialPopRef.current === blank) officialPopRef.current = null;
      };
      const timeout = window.setTimeout(() => {
        controller.abort();
        close();
      }, 15000);
      void fetchAgyOfficial(expectedHostId, controller.signal, click.context()).then(
        (result) => {
          window.clearTimeout(timeout);
          if (
            controller.signal.aborted ||
            generation !== officialGeneration.current ||
            epoch !== currentPairingEpoch()
          )
            return close();
          try {
            if (!result || typeof result !== "object" || result.hostId !== expectedHostId) {
              saveOfficial();
              close();
              return;
            }
            const next = validOfficialUrl(result.officialUrl) ? result.officialUrl : undefined;
            saveOfficial(next);
            if (next) navigate(next);
            else close();
          } catch {
            // 响应处理/导航异常不当作传输失败回退缓存。
            close();
          }
        },
        (e: unknown) => {
          window.clearTimeout(timeout);
          if (
            controller.signal.aborted ||
            generation !== officialGeneration.current ||
            epoch !== currentPairingEpoch()
          )
            return close();
          if (e instanceof ApiError && (e.status === 403 || e.status === 409)) {
            // 明确失权/主机变化：清除该主机的缓存地址，不再允许回退。
            close();
            saveOfficial();
            if (revoked(e)) expire.current();
            return;
          }
          // 无法重新确认地址时不能把已移除的缓存链接交给新窗口。
          close();
        }
      );
    };
    return () => {
      officialRequest.current?.abort();
      if (officialPopRef.current && !officialPopRef.current.closed) officialPopRef.current.close();
      officialPopRef.current = null;
    };
  }, [expectedHostId, url, bodyReadable, epoch, saveOfficial]);
  const messages =
    meta?.reason === "recorded" && meta.capabilities?.read === true ? (page?.messages ?? []) : [];
  const keys = stableMessageKeys(messages);
  const renderMessageActions = useMessageActions(messages);
  const { fontScale } = useSyncExternalStore(
    subscribeRemotePreferences,
    currentRemotePreferences,
    currentRemotePreferences
  );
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
  // 发送资格与正文阅读资格独立（Task 07）：正文可读时正常进入核验/发送；
  // 正文暂不可读但仍有待核对动作时，保留只读核对/人工确认入口。
  // 订阅标记核销/写入：标记清除后即时退出恢复，无需等待下一次轮询。
  const pendingMarkerJson = useSyncExternalStore(subscribeMarkers, () => {
    if (!expectedHostId) return "";
    const found = pendingActionFor(expectedHostId, session.id, session.form);
    return found ? JSON.stringify([found.key, found.viewId, found.actionId]) : "";
  });
  const pendingAction = useMemo(() => {
    if (!expectedHostId || !pendingMarkerJson) return undefined;
    const [key, viewId, actionId] = JSON.parse(pendingMarkerJson) as [string, string, string];
    return { key, viewId, actionId };
  }, [expectedHostId, pendingMarkerJson]);
  // 只在正文确实不可读/出错/窗口退出时启用恢复模式；首次加载期间不得抢跑自动核对。
  // 统一可读性判据：pageReadable 反映实际正文（含非空消息）与文件接口的不可读结论。
  const recoveryBase =
    !accessRevoked &&
    error !== "expired" &&
    !!pendingAction &&
    (windowDetached || !!error || (!!page && !pageReadable));
  const discovered =
    (cliDeclaration && (bodyReadable || recoveryBase)) || (!!pendingAction && recoveryBase && cli);
  // App 只取历史核对作用域。即便旧服务附带写票也绝不交给操作组件。
  const appHistory =
    app &&
    !unknown &&
    bodyReadable &&
    !meta?.archiveVersion &&
    declaration?.form === "app" &&
    declaration.hostId === expectedHostId &&
    declaration.sessionId === session.id &&
    declaration.phase === "unknown" &&
    declaration.binding === undefined &&
    declaration.reason === "antigravity_read_only" &&
    Array.isArray(declaration.allowed) &&
    !declaration.allowed.length;
  const revoke = useCallback(
    (retry = false, structured = false) => expire.current(retry, structured),
    []
  );
  const canCheck =
    !recoveryBase &&
    !readFailure &&
    !awaitingBody &&
    (discovered || appHistory) &&
    (session.status === "idle" || session.status === "processing" || meta?.pending === true);
  const {
    control: checked,
    display: presented,
    failed: controlFailed,
    refusalReason,
    checking,
    focusRequired,
    failureReason,
    renderTrace,
  } = useControlView(
    canCheck ? declaration : undefined,
    epoch,
    revoke,
    controlRefresh,
    loaded?.trace ?? trace,
    !!page || !!error || !expectedHostId || !!windowDetached,
    meta?.operationStatus,
    trace
  );
  const control = cli ? checked : undefined;
  const display = cli ? presented : undefined;
  const previous: ControlView | undefined =
    app && checked
      ? {
          hostId: checked.hostId,
          sessionId: checked.sessionId,
          form: "app",
          phase: "unknown",
          allowed: [],
          viewId: checked.viewId,
          checkScope: checked.checkScope,
        }
      : control;
  const localEditor =
    cli && !!session.id.trim() && bodyReadable && meta?.archiveVersion === undefined;
  // 等待锁只跟随原动作标记，不依赖 /view 有无票据及其阶段。首次挂载仍先验正文。
  const recoveryEnabled =
    !accessRevoked &&
    error !== "expired" &&
    !!pendingAction &&
    (recoveryBase || localEditor || (app && !!page && !unknown));
  const view =
    cli &&
    !meta?.pending &&
    !control?.pending &&
    (session.status === "idle" || control?.phase === "busy")
      ? control
      : undefined;
  const messageWritable =
    !meta?.pending &&
    !control?.pending &&
    (cliIntent(view) === "send" || (cliIntent(view) === "queue" && validQueuePage(view?.outbox)));
  useLayoutEffect(() => {
    if (control)
      renderTrace
        ?.begin("B3.05")
        .end("ok", messageWritable && !pendingAction ? null : draftTraceReason(refusalReason));
    else if (localEditor && (!canCheck || controlFailed))
      (renderTrace ?? loaded?.trace)?.begin("B3.05").end("ok", "draft_only");
  }, [
    renderTrace,
    refusalReason,
    control,
    messageWritable,
    localEditor,
    canCheck,
    controlFailed,
    loaded?.trace,
    pendingAction,
  ]);
  const cliSendReason =
    cli && !messageWritable
      ? (refusalReason ??
        cliSendUnavailableReason(
          detached,
          error,
          meta,
          control,
          readFailure ?? failureReason,
          session.statusUncertain,
          checking,
          canCheck && focusRequired
        ))
      : undefined;
  const recheck = () => {
    renewTrace();
    refreshNow.current();
    if (cliDeclaration && !readFailure) setControlRefresh((n) => n + 1);
  };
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
  const sheetOpen = shellMode ? !!presentation?.detail : filePanelOpen || !!preview;
  const conversationBody = (
    <>
      <div
        ref={area}
        hidden={!!preview && effectivePreviewMode === "fullscreen"}
        className="min-h-0 min-w-0 flex-1 space-y-4 overflow-y-auto overscroll-contain px-4 pt-3 pb-6"
        data-testid="message-area"
        data-font-scale={fontScale}
      >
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
            data-agy-answer={m.kind === "assistant" && m.role === "assistant" ? "" : undefined}
            data-testid={`msg-${m.seq}`}
            className="flex w-full min-w-0 flex-col text-[length:var(--read-body,14px)] [overflow-wrap:anywhere]"
          >
            {isProcessFoldable(m) ? (
              <details className="group">
                <summary className="fold-row-minimal min-h-10">
                  <ChevronRight size={15} className="shrink-0 group-open:rotate-90" aria-hidden />
                  {collapsedLabel(m)}
                </summary>
                <div className="fold-body-minimal">{renderBody(m)}</div>
              </details>
            ) : m.kind === "user" ? (
              <div className="max-w-[85%] self-end rounded-2xl bg-[var(--user-bubble-bg)] px-3 py-2">
                {renderBody(m)}
              </div>
            ) : (
              renderBody(m)
            )}
            {renderMessageActions(m)}
          </article>
        ))}
      </div>
      <AgyTraceContext value={trace}>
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
            reader={
              localEditor
                ? {
                    draftScope: meta?.draftScope,
                    declared: cliDeclaration,
                    reason: cliSendReason,
                    recheck,
                  }
                : undefined
            }
            active={discovered || recoveryEnabled}
            recovery={
              recoveryEnabled && pendingAction
                ? { viewId: pendingAction.viewId, actionId: pendingAction.actionId }
                : undefined
            }
            expire={revoke}
            refresh={() => refreshAfterAction.current()}
            onObserved={() => refreshNow.current()}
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
        {app && recoveryEnabled && pendingAction && (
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
            active={recoveryEnabled}
            recovery={{ viewId: pendingAction.viewId, actionId: pendingAction.actionId }}
            expire={revoke}
            refresh={() => refreshAfterAction.current()}
            view={{
              hostId: expectedHostId,
              sessionId: session.id,
              form: "app",
              phase: "unknown",
              allowed: [],
            }}
          />
        )}
      </AgyTraceContext>
    </>
  );
  const sheetBar = (
    <div
      data-testid="sheet-bar"
      className="flex shrink-0 items-center gap-2 border-b border-[var(--cb)] bg-[var(--cbg)] px-3 py-2"
    >
      <button
        type="button"
        data-testid="sheet-tab-files"
        aria-pressed={filePanelOpen && !preview}
        onClick={() => {
          setPreview(undefined);
          setFilePanelOpen(true);
        }}
        className="ui-tab shrink-0"
      >
        {i18n.t("mobile.detail.tabFiles")}
      </button>
      <span className="ml-auto flex shrink-0 items-center gap-1">
        {!preview && !shellMode && (
          <PreviewModeSwitcher
            mode={previewMode}
            onChange={setPreviewMode}
            testIdPrefix="preview-toggle"
          />
        )}
        <button
          type="button"
          data-testid="preview-close"
          aria-label={i18n.t("mobile.detail.closePreview")}
          onClick={closeSheet}
          className="shrink-0 rounded-full p-1 text-[var(--mut)] hover:bg-[var(--cb)] dark:hover:bg-[var(--btnp)]"
        >
          <X size={16} />
        </button>
      </span>
    </div>
  );
  const detailShell = (
    <div
      data-testid="preview-shell"
      data-sheet="files"
      data-open={preview ? "file" : "none"}
      data-mode={effectivePreviewMode}
      className="flex h-full min-h-0 min-w-0 flex-col"
    >
      {sheetBar}
      {preview ? (
        <div data-testid="sheet-content" className="flex min-h-0 min-w-0 flex-1 flex-col">
          <FilePreview
            agyTraceRef={traceRef}
            session={session}
            filePath={preview.path}
            fragment={preview.fragment}
            address={{
              hostId: expectedHostId,
              sessionId: session.id,
              agentType: session.agentType,
              path: preview.path,
              ...(preview.fragment ? { fragment: preview.fragment } : {}),
            }}
            mode={effectivePreviewMode}
            refreshKey={previewSeq}
            openFrom={preview.backToList ? "tree" : "message"}
            onBack={
              preview.backToList
                ? () => {
                    setPreview(undefined);
                    setFilePanelOpen(true);
                  }
                : undefined
            }
            onAccessLost={onAccessLost}
            onClose={closeSheet}
          />
        </div>
      ) : (
        <div data-testid="sheet-board" className="flex min-h-0 min-w-0 flex-1 flex-col">
          <FilePanel
            entries={fileEntries}
            truncated={fileScope === 200 ? pageTruncated : scopedTruncated}
            scope={fileScope}
            loading={
              pageReadable &&
              !fileLoadError &&
              (fileLoading ||
                (fileScope === 200 && !pageLoaded) ||
                (fileScope !== 200 && scopedFiles === null))
            }
            status={
              !pageReadable
                ? "unreadable"
                : fileLoadError
                  ? "error"
                  : fileLoading ||
                      (fileScope === 200 && !pageLoaded) ||
                      (fileScope !== 200 && scopedFiles === null)
                    ? "loading"
                    : "ready"
            }
            onScopeChange={changeFileScope}
            onOpenFile={openFromList}
          />
        </div>
      )}
    </div>
  );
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
          {!writable && !cliSendReason && (
            <p className="flex min-w-0 flex-[1_1_13rem] items-start gap-1.5 text-xs leading-relaxed text-[var(--mut)]">
              <LockKeyhole size={13} className="mt-0.5 shrink-0" aria-hidden />
              {i18n.t("mobile.antigravity.readonly")}
            </p>
          )}
          {cliSendReason && !localEditor && (
            <p
              aria-live="polite"
              className="basis-full text-xs leading-relaxed text-[var(--mut)]"
              data-testid="agy-send-unavailable"
              data-reason={cliSendReason}
            >
              {i18n.t(`mobile.antigravity.sendUnavailable.${cliSendReason}`)}
            </p>
          )}
          {(cli || app) && <TraceBadge trace={trace} />}
          {!shellMode && (
            <button
              type="button"
              data-testid="file-panel-button"
              aria-label={i18n.t("mobile.detail.filePanel")}
              aria-pressed={filePanelOpen || !!preview}
              onClick={toggleSheet}
              className={`inline-flex min-h-10 shrink-0 items-center gap-1.5 rounded-lg border px-3 text-xs font-medium ${
                filePanelOpen || preview
                  ? "border-[var(--control-edge)] bg-[var(--control-fill)] text-[var(--tx)]"
                  : "border-[var(--stroke-subtle)] text-[var(--mut)]"
              }`}
            >
              <PanelLeft size={14} aria-hidden />
              {i18n.t("mobile.detail.filePanel")}
            </button>
          )}
          {url && (
            <button
              className="inline-flex min-h-10 shrink-0 items-center gap-1.5 rounded-lg border border-[var(--control-edge)] bg-[var(--control-fill)] px-3 text-xs font-medium text-[var(--accent-label)] active:bg-[var(--control-hover)]"
              onClick={() => openOfficialRef.current()}
            >
              {i18n.t("mobile.antigravity.official")}
              <ExternalLink size={14} aria-hidden />
            </button>
          )}
        </div>
        {cli &&
          !unknown &&
          !control?.pending &&
          (control?.preToolReason === "approval_record_missing" ||
            control?.preToolReason === "approval_test_restart_required") && (
            <p className="pt-2 text-xs">
              {i18n.t("mobile.antigravity.pendingCard." + control.preToolReason)}
            </p>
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
      {previous && !unknown && !recoveryEnabled && (
        <PreviousDecisions
          view={previous}
          epoch={epoch}
          expire={revoke}
          refresh={() => refreshAfterAction.current()}
        />
      )}
      {cli && display && !unknown && !recoveryEnabled && (
        <ModePicker
          renewing={!control}
          view={display}
          epoch={epoch}
          expire={revoke}
          refresh={() => refreshAfterAction.current()}
        />
      )}
      {display?.pending && !unknown && !recoveryEnabled && (
        <PendingCard
          renewing={!control}
          view={display}
          pending={display.pending}
          epoch={epoch}
          expire={revoke}
          refresh={() => refreshAfterAction.current()}
        />
      )}
      {shellMode ? (
        /* 工作区外壳（Task 17）：复用通用 WorkspacePanes（与 SessionDetail 同一实现），
           本组件只提供消息与文件数据，不维护第二套左右布局。 */
        <WorkspacePanes
          presentation={presentation!}
          ratio={fileRatioH}
          onRatioChange={changeRatio}
          conversation={conversationBody}
          detail={detailShell}
        />
      ) : sheetOpen && preview && (previewMode === "split" || previewMode === "split-h") ? (
        <div
          data-testid="split-container"
          data-split={previewMode}
          className={`flex min-h-0 flex-1 ${previewMode === "split" ? "flex-col" : "flex-row"}`}
        >
          <div data-testid="pane-conversation" className="flex min-h-0 min-w-0 flex-1 flex-col">
            <div className="flex min-h-0 flex-1 flex-col">{conversationBody}</div>
          </div>
          <div
            data-testid="split-file-pane"
            className={`flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden border-[var(--cb)] ${
              previewMode === "split" ? "border-t" : "border-l"
            }`}
          >
            {detailShell}
          </div>
        </div>
      ) : (
        <div className="flex min-h-0 flex-1 flex-col">{conversationBody}</div>
      )}
      {!shellMode &&
        sheetOpen &&
        !(preview && (previewMode === "split" || previewMode === "split-h")) && (
          <div
            data-testid={preview ? "preview-overlay" : "file-panel-drawer"}
            className={
              preview
                ? "fixed inset-0 z-50 flex flex-col bg-[var(--cbg)]"
                : "flex min-h-0 flex-1 flex-col border-t border-[var(--stroke-subtle)]"
            }
          >
            {detailShell}
          </div>
        )}
    </section>
  );
}
