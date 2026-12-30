import { publishActionConclusion } from "./opencodeActionAnchors";
import { trackAnchorCleanup } from "./opencodeAnchorCleanup";
import type { PreviousDispatch } from "./opencodePreviousDispatch";
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import i18n from "@/i18n";
import { ApiError } from "./api";
import OpenCodeQueuePreview, { QueuePreviewGroup } from "./OpenCodeQueuePreview";
import { queuePreview } from "./queuePreview";
import {
  abandonUnconfirmedOpenCodeAction,
  isUserAbandoned,
  confirmOpenCodeActionUnknown,
  fetchNativeOutbox,
  isConclusiveAction,
  isDefiniteRefusal,
  isRevisionStaleError,
  nativeErrorCode,
  nativeErrorKey,
  newNativeActionId,
  readOpenCodeAction,
  apiErrorConnectivityStages,
  submitOpenCodeAction,
  verifyOpenCodeActionWithTimeout,
  withdrawLegacyOutboxToDraft,
  type ActionView,
  type NativeOperation,
  type OutboxSnapshot,
  type PublicNativeView,
} from "./opencodeNativeApi";
import { operationState, type OperationDecision } from "./opencodeOperationState";

/** 将本地排队项的后端原因码映射为国际化文案键。 */
function permanentlyBlocked(reason?: string | null): boolean {
  return (
    reason === "OC_ROUTE_WINDOW_MISMATCH" ||
    reason === "OC_ATTACHMENT_REFUSED" ||
    reason === "OC_WINDOW_SCOPE_SHARED"
  );
}

function queuedReasonKey(reasonCode: string): string {
  switch (reasonCode) {
    case "previous_dispatch_manual_only":
      return "manualOnly";
    case "OC_BINDING_STALE":
      return "needsRebind";
    case "OC_ATTACHMENT_REFUSED":
      return "attachmentUnavailable";
    case "OC_ACTION_CONFLICT":
      return "waitingPreviousTurn";
    case "OC_GENERATION_MISMATCH":
      return "generationMismatch";
    case "OC_WINDOW_SCOPE_SHARED":
      return "windowScopeShared";
    case "OC_ROUTE_WINDOW_MISMATCH":
      return "routeWindowMismatch";
    case "previous_turn_unconfirmed":
    case "turn_end_unconfirmed":
    case "waiting_previous_turn_end":
      return "waitingTurnEnd";
    case "OC_READ_BUSY":
      return "readBusy";
    case "paused":
    case "outbox_paused":
      return "pausedInline";
    default:
      return "waitingConnection";
  }
}

export interface OutboxPauseControl {
  paused: boolean;
  revision: number | null;
  canPause: boolean;
  needsReview?: boolean;
  fifoPending?: boolean;
  readyDispatchView?: PublicNativeView;
  canResume: boolean;
  busy: boolean;
  toggle: () => void;
}

interface Props {
  sessionId: string;
  bindingToken: string | null;
  readBindingToken?: string | null;
  confirmUnknownAllowed?: boolean;
  refreshKey?: string;
  /** P3-3：同 SID 双窗的逐窗身份。在场时 outbox 读取与全部本地控制请求都随附该身份，
   *  控制锚（sessionStorage 键 + 进程内记忆 + 变更事件）也按窗口隔离——同 SID 的
   *  两窗各有自己的待发队列与控制锚，切窗绝不串读/串控。缺省 = 旧单槽形态。 */
  windowIdentity?: string;
  capabilityRevision?: string;
  /** 当前运行回合（busy turn）的对象修订号，用于中断类插队冻结校验。 */
  objectRevision?: string;
  /** 会话运行态（`"idle"` / `"running"` / 未知），用于分流空闲立即发送与运行中插队。 */
  runtimeState?: string;
  initialModeOnly?: boolean;
  previousDispatch?: PreviousDispatch;
  dispatchRefreshPending?: boolean;
  dispatchView?: PublicNativeView;
  onPreviousDispatchRefresh?: () => void;
  operationDecisions?: Record<string, OperationDecision>;
  onOutboxControlChange?: (ctrl: OutboxPauseControl | null) => void;
  /** 已由权威视图确认的写阻断码：B1 同实例归属门 + 归属未证呈现族（H05 起传导
   *  能力表归属/门族码——路由级码优先，能力表带 `OC_INSTANCE_*` / `OC_GATE_*` 时
   *  同样传入，见 OpenCodeNativePanel 的 viewWriteBlockedCode）。只用于呈现/禁用
   *  本地写控件，**不影响**既有未决动作的只读核对：可能已写出的动作仍按未知保留锚。 */
  writeBlockedCode?: string | null;
  /** I2：服务读取失败 ⇒ 本组件手里的 outbox 快照与绑定令牌都是旧快照的附属，
   *  不是当前可写凭证：**新派发类操作**（rebind_outbox 重新确认发送）一律禁止
   *  （按钮禁用 + execute 层双重闸）。本地撤回不受影响（后端 local_only，
   *  只动兔维斯尚未派发的本地项，零原生写）；既有动作的只读核对保持开放。 */
  readFailed?: boolean;
  previewUnavailable?: boolean;
  beginActionConnectivity?: () => (stages: unknown) => void;
  onBindingRefusal?: (code: string) => void;
  /** 暂停说明和暂存按钮由输入区统一展示。本组件是 outbox 快照的唯一读取方，因此把权威
   *  `paused` 值上报给面板；未暂停/读不到时恒报 false（不猜）。 */
  onPausedChange?: (paused: boolean) => void;
  /** 「重新编辑」：面板执行防覆盖确认/回填/聚焦（本组件不直接改父状态）。
   *
   *  返回 null = 用户取消（或正文不可得）：此时**不得撤回**，原队列项原样保留；
   *  返回提交函数 = 冲突已确认，等本地撤回成功后再调用它回填草稿并聚焦
   *  （等待期间用户又改了输入框则提交函数自行放弃回填，绝不覆盖新输入）。 */
  onEditDraft?: (text: string) => (() => void) | null;
  /** 输入框是否已有未提交草稿（用于旧版「撤回并取回草稿」前确认防覆盖）。 */
  hasLocalDraft?: boolean;
  /** 旧版遗留 `queued` 项已成功撤回并取回冻结草稿原文。 */
  onLegacyDraftRecovered?: (actionId: string, draftText: string) => void;
  /** 在发起旧版撤回请求前捕获输入框 `draftRevision`；返回提交函数以便响应返回后防覆盖回填且只 refresh 一次。 */
  onPrepareLegacyDraft?: () => (actionId: string, draftText: string) => void;
  /** 旧版遗留项 / 孤儿本地锚已收敛或解锁，同步清理面板层 `sessionStorage` 锚。 */
  onLegacyActionResolved?: (actionId: string) => void;
  /** 原消息在面板和队列同时出现时，仅将当前窗口核对到的同一动作交给面板。 */
  onReviewed?: (action: ActionView) => void;
  concludedActionIds?: ReadonlySet<string>;
  onControlAnchorChange?: (id: string | null) => void;
}
/** 控制锚的存储键：逐窗身份在场时追加窗口段（与面板动作锚
 *  `tuvis.opencodeNative.action.<sid>.window.<encoded>` 同一约定），同 SID 双窗
 *  各持各的锚；缺省（旧单槽）保持既有键逐字不变。 */
function anchorKey(sessionId: string, windowIdentity?: string) {
  return windowIdentity
    ? `tuvis.opencodeNative.outboxControl.${sessionId}.window.${encodeURIComponent(windowIdentity)}`
    : `tuvis.opencodeNative.outboxControl.${sessionId}`;
}
/** 进程内记忆 / 变更事件的隔离键（不落存储）：同 SID 双窗不得共享未决锚。 */
function controlScopeKey(sessionId: string, windowIdentity?: string) {
  return windowIdentity ? `${sessionId}\u0000${windowIdentity}` : sessionId;
}
// 绑定只留在内存；重载后未知归属的 action ID 对所有目标保守锁定。
const controlBindings = new Map<string, Map<string, string | null>>();
const volatileControls = new Map<string, Set<string>>();
const observedControls = new Map<string, Set<string>>();
const removedControls = new Map<string, Set<string>>();
const postingControls = new Set<string>();
/** 测试用例边界隔离；生产运行不得清空未决控制。 */
export function resetQueueControlMemoryForTests(): void {
  if (import.meta.env.MODE !== "test") return;
  controlBindings.clear();
  volatileControls.clear();
  observedControls.clear();
  removedControls.clear();
  postingControls.clear();
}
// 旧组件的原请求在重挂后才返回时，按原 ID 同步当前面板的清单和控制锚。
function concludeControl(sessionId: string, id: string, windowIdentity?: string) {
  if (!storedIds(sessionId, windowIdentity).includes(id)) return;
  removeControlAnchor(sessionId, id, windowIdentity);
  publishActionConclusion(sessionId, id, windowIdentity);
}
const CONTROL_ANCHOR_CHANGED = "tuvis:opencode-control-anchor-changed";
function notifyControls(sessionId: string, windowIdentity?: string): void {
  globalThis.dispatchEvent?.(
    new CustomEvent(CONTROL_ANCHOR_CHANGED, { detail: controlScopeKey(sessionId, windowIdentity) })
  );
}
function historyKey(sessionId: string, windowIdentity?: string) {
  return `${anchorKey(sessionId, windowIdentity)}.ids`;
}
function readPersistedIds(sessionId: string, windowIdentity?: string): string[] | null {
  // 两份存储独立读取：任一份损坏仍保留另一份可读的 ID，但不允许覆盖未知内容。
  const scope = controlScopeKey(sessionId, windowIdentity);
  let observed = observedControls.get(scope);
  if (!observed) {
    observed = new Set();
    observedControls.set(scope, observed);
  }
  let primary: string | null = null;
  let primaryReadable = true;
  try {
    primary = sessionStorage.getItem(anchorKey(sessionId, windowIdentity));
  } catch {
    primaryReadable = false;
  }
  try {
    const raw = sessionStorage.getItem(historyKey(sessionId, windowIdentity));
    const parsed: unknown = raw === null ? [] : JSON.parse(raw);
    if (!Array.isArray(parsed)) throw new Error("invalid control anchor history");
    const ids = parsed.filter((id): id is string => typeof id === "string" && id !== "");
    const historyComplete = ids.length === parsed.length;
    for (const id of ids) if (!removedControls.get(scope)?.has(id)) observed.add(id);
    if (primary && !ids.includes(primary)) ids.push(primary);
    if (primary && !removedControls.get(scope)?.has(primary)) observed.add(primary);
    return primaryReadable && historyComplete ? ids : null;
  } catch {
    if (primary && !removedControls.get(scope)?.has(primary)) observed.add(primary);
    return null;
  }
}
function storedIds(sessionId: string, windowIdentity?: string): string[] {
  const scope = controlScopeKey(sessionId, windowIdentity);
  const ids = readPersistedIds(sessionId, windowIdentity) ?? [];
  for (const id of observedControls.get(scope) ?? []) if (!ids.includes(id)) ids.push(id);
  for (const id of volatileControls.get(scope) ?? []) if (!ids.includes(id)) ids.push(id);
  return ids.filter((id) => !removedControls.get(scope)?.has(id));
}
function storedAnchor(
  sessionId: string,
  binding: string | null,
  windowIdentity?: string
): string | null {
  const known = controlBindings.get(controlScopeKey(sessionId, windowIdentity));
  return (
    storedIds(sessionId, windowIdentity).find(
      (id) => binding === null || !known?.has(id) || known.get(id) === binding
    ) ?? null
  );
}
function addControlAnchor(
  sessionId: string,
  id: string,
  binding: string | null,
  windowIdentity?: string
): boolean {
  const scope = controlScopeKey(sessionId, windowIdentity);
  const persisted = readPersistedIds(sessionId, windowIdentity);
  const ids = storedIds(sessionId, windowIdentity);
  if (!ids.includes(id)) ids.push(id);
  let known = controlBindings.get(scope);
  if (!known) {
    known = new Map();
    controlBindings.set(scope, known);
  }
  known.set(id, binding);
  let observed = observedControls.get(scope);
  if (!observed) {
    observed = new Set();
    observedControls.set(scope, observed);
  }
  observed.add(id);
  let oldHistory: string | null = null;
  let historyWritten = false;
  try {
    if (persisted === null) throw new Error("control anchor history unavailable");
    oldHistory = sessionStorage.getItem(historyKey(sessionId, windowIdentity));
    sessionStorage.setItem(historyKey(sessionId, windowIdentity), JSON.stringify(ids));
    historyWritten = true;
    sessionStorage.setItem(anchorKey(sessionId, windowIdentity), id);
    notifyControls(sessionId, windowIdentity);
    return true;
  } catch {
    let rolledBack = !historyWritten;
    if (historyWritten) {
      try {
        if (oldHistory === null) sessionStorage.removeItem(historyKey(sessionId, windowIdentity));
        else sessionStorage.setItem(historyKey(sessionId, windowIdentity), oldHistory);
        rolledBack = true;
      } catch {
        /* 无法回滚时保留本页恢复入口 */
      }
    }
    if (rolledBack) {
      known.delete(id);
      observed.delete(id);
    } else {
      let pending = volatileControls.get(scope);
      if (!pending) {
        pending = new Set();
        volatileControls.set(scope, pending);
      }
      pending.add(id);
    }
    notifyControls(sessionId, windowIdentity);
    return false;
  }
}
export function resolveStoredControl(sessionId: string, id: string, windowIdentity?: string) {
  if (storedIds(sessionId, windowIdentity).includes(id))
    removeControlAnchor(sessionId, id, windowIdentity);
}
function removeControlAnchor(sessionId: string, id: string, windowIdentity?: string): void {
  const scope = controlScopeKey(sessionId, windowIdentity);
  const persisted = readPersistedIds(sessionId, windowIdentity);
  const ids = storedIds(sessionId, windowIdentity).filter((item) => item !== id);
  controlBindings.get(scope)?.delete(id);
  volatileControls.get(scope)?.delete(id);
  observedControls.get(scope)?.delete(id);
  let removed = removedControls.get(scope);
  if (!removed) {
    removed = new Set();
    removedControls.set(scope, removed);
  }
  removed.add(id);
  try {
    if (persisted === null) throw new Error("control anchor history unavailable");
    if (ids.length)
      sessionStorage.setItem(historyKey(sessionId, windowIdentity), JSON.stringify(ids));
    else sessionStorage.removeItem(historyKey(sessionId, windowIdentity));
    if (sessionStorage.getItem(anchorKey(sessionId, windowIdentity)) === id) {
      if (ids.length)
        sessionStorage.setItem(anchorKey(sessionId, windowIdentity), ids[ids.length - 1]);
      else sessionStorage.removeItem(anchorKey(sessionId, windowIdentity));
    }
    if (readPersistedIds(sessionId, windowIdentity)?.includes(id) !== false)
      throw Error("control cleanup failed");
    trackAnchorCleanup("control", sessionId, windowIdentity, id);
    removed.delete(id);
    if (!removed.size) removedControls.delete(scope);
  } catch {
    trackAnchorCleanup("control", sessionId, windowIdentity, id, () =>
      removeControlAnchor(sessionId, id, windowIdentity)
    );
  }
  notifyControls(sessionId, windowIdentity);
}

/** 所有者分列。未知动作只核对。本地暂停态经 `onPausedChange` 上报给面板
 *  （暂停由输入区呈现，队列区不重复提示）。 */
// 仅控制运行中插队按钮可见性；按 D24 现行裁决（2026-12-25），后端同步以
// OC_GATE_SEMANTICS_UNPROVEN 拒绝 PromoteInbox / Send(Steer) / 非空闲 PrioritizeOutbox，
// 空闲态 PrioritizeOutbox(idle) 仍放行。
export const SHOW_OPENCODE_STEER_CONTROLS = false;

export default function OpenCodeNativeQueue(props: Props) {
  return (
    <QueuePreviewGroup standaloneFallback>
      <OpenCodeNativeQueueBody {...props} />
    </QueuePreviewGroup>
  );
}

function OpenCodeNativeQueueBody({
  sessionId,
  bindingToken,
  readBindingToken = bindingToken,
  confirmUnknownAllowed = false,
  refreshKey,
  windowIdentity,
  capabilityRevision,
  objectRevision,
  runtimeState,
  initialModeOnly,
  previousDispatch,
  dispatchRefreshPending,
  dispatchView,
  onPreviousDispatchRefresh,
  operationDecisions,
  onOutboxControlChange,
  writeBlockedCode,
  readFailed = false,
  previewUnavailable = false,
  beginActionConnectivity,
  onBindingRefusal,
  onPausedChange,
  onEditDraft,
  hasLocalDraft = false,
  onLegacyDraftRecovered,
  onPrepareLegacyDraft,
  onLegacyActionResolved,
  onReviewed,
  concludedActionIds,
  onControlAnchorChange,
}: Props) {
  // 前序事实刷新后，先重读原窗队列，不能给旧行修订配上新确认。
  const [loaded, setLoaded] = useState<{
    snapshot: OutboxSnapshot;
    view?: PublicNativeView;
  } | null>(null);
  const snapshot = loaded?.snapshot ?? null;
  const dispatchViewRef = useRef(dispatchView);
  useLayoutEffect(() => {
    dispatchViewRef.current = dispatchView;
  }, [dispatchView]);
  const [error, setError] = useState(false);
  const [legacyError, setLegacyError] = useState(false);
  const [loadError, setLoadError] = useState(false);
  const [busy, setBusy] = useState(false);
  const [anchor, setAnchor] = useState<string | null>(() =>
    storedAnchor(sessionId, readBindingToken, windowIdentity)
  );
  useLayoutEffect(() => {
    onControlAnchorChange?.(anchor);
  }, [anchor, onControlAnchorChange]);
  const [anchorMissingOnServer, setAnchorMissingOnServer] = useState(false);
  const [historyIncomplete, setHistoryIncomplete] = useState(
    () => readPersistedIds(sessionId, windowIdentity) === null
  );
  const syncControlAnchors = useCallback(() => {
    setHistoryIncomplete(readPersistedIds(sessionId, windowIdentity) === null);
    setAnchor(storedAnchor(sessionId, readBindingToken, windowIdentity));
  }, [sessionId, readBindingToken, windowIdentity]);
  /** 最近一次本地控制的受控拒绝文案（i18n 键）；null = 只有通用提示。 */
  const [noticeKey, setNoticeKey] = useState<string | null>(null);
  const busyRef = useRef(false);
  const loadEpoch = useRef(0);
  const latestContextRef = useRef({
    sessionId,
    windowIdentity,
    bindingToken,
    readBindingToken,
    capabilityRevision,
    objectRevision,
    runtimeState,
    initialModeOnly,
    items: snapshot?.items ?? [],
  });
  useLayoutEffect(() => {
    loadEpoch.current += 1;
    setLoaded(null);
    setLoadError(false);
    syncControlAnchors();
    busyRef.current = false;
    setBusy(false);
    setError(false);
    setLegacyError(false);
    setAnchorMissingOnServer(false);
    setNoticeKey(null);
    return () => {
      loadEpoch.current += 1;
    };
  }, [sessionId, readBindingToken, windowIdentity, syncControlAnchors]);
  useLayoutEffect(() => {
    latestContextRef.current = {
      sessionId,
      windowIdentity,
      bindingToken,
      readBindingToken,
      capabilityRevision,
      objectRevision,
      runtimeState,
      initialModeOnly,
      items: snapshot?.items ?? [],
    };
  });
  // 同一个队列修订下，另一原窗也能推进手动行的派发水位。乱序成功与失败
  // 均不得覆盖已经采纳的较新读取，慢请求未返回时仍允许前序成功落地。
  const nextRead = useRef(0);
  const appliedRead = useRef(0);
  const load = useCallback(
    async (signal?: AbortSignal) => {
      if (!readBindingToken) return;
      const epoch = loadEpoch.current;
      const request = ++nextRead.current;
      const canApply = () =>
        !signal?.aborted &&
        loadEpoch.current === epoch &&
        dispatchViewRef.current === dispatchView &&
        request > appliedRead.current;
      try {
        const value = await fetchNativeOutbox(sessionId, signal, readBindingToken, windowIdentity);
        if (canApply() && value.sessionId === sessionId) {
          appliedRead.current = request;
          setLoaded((previous) =>
            previous && previous.snapshot.revision > value.revision
              ? previous
              : { snapshot: value, view: dispatchView }
          );
          setLoadError(false);
        }
      } catch {
        if (canApply()) {
          appliedRead.current = request;
          setLoadError(true);
        }
      }
    },
    [sessionId, readBindingToken, windowIdentity, dispatchView]
  );
  const settle = useCallback(
    (action: ActionView, actionId: string, epoch: number) => {
      if (action.actionId !== actionId) return;
      if (isConclusiveAction(action) || action.state === "queued" || isUserAbandoned(action)) {
        if (action.state === "queued") {
          if (loadEpoch.current !== epoch) return;
          removeControlAnchor(sessionId, actionId, windowIdentity);
        } else concludeControl(sessionId, actionId, windowIdentity);
        if (loadEpoch.current !== epoch) return false;
        setAnchorMissingOnServer(false);
        setAnchor(storedAnchor(sessionId, readBindingToken, windowIdentity));
        if (action.state === "not_accepted" || action.state === "not_sent") {
          setNoticeKey("mobile.openCodeNative.outbox.controlRejected");
          setError(true);
        }
      }
    },
    [sessionId, readBindingToken, windowIdentity]
  );
  useLayoutEffect(() => {
    const onChange = (event: Event) => {
      if ((event as CustomEvent<string>).detail === controlScopeKey(sessionId, windowIdentity))
        syncControlAnchors();
    };
    globalThis.addEventListener?.(CONTROL_ANCHOR_CHANGED, onChange);
    return () => globalThis.removeEventListener?.(CONTROL_ANCHOR_CHANGED, onChange);
  }, [sessionId, windowIdentity, syncControlAnchors]);
  useEffect(() => {
    if (!readBindingToken) return;
    const controller = new AbortController();
    void load(controller.signal);
    const timer = setInterval(() => void load(controller.signal), 2000);
    return () => {
      controller.abort();
      clearInterval(timer);
    };
  }, [load, refreshKey, readBindingToken]);
  // 暂停态上报（2026-11-22 用户口径）：本组件是 outbox 快照的唯一读取方；面板据此
  // 在发送键上体现暂停（简短文案），不再有独立说明框。读不到快照时恒报 false（不猜）。
  const pausedNow = snapshot?.paused === true;
  useEffect(() => {
    onPausedChange?.(pausedNow);
  }, [onPausedChange, pausedNow]);
  useEffect(() => {
    const id = anchor;
    if (!id || postingControls.has(id)) return;
    const epoch = loadEpoch.current;
    let current = true;
    void readOpenCodeAction(id)
      .then((action) => {
        if (current) settle(action, id, epoch);
      })
      .catch(() => {});
    return () => {
      current = false;
    };
  }, [anchor, sessionId, readBindingToken, settle]);
  /** `onAccepted`：仅在本次提交拿到**确定已受理/已定案**的回执时调用（本地撤回回填
   *  只走这条；未确认/被拒绝不回填，避免与仍在队列的原项重复）。 */
  const execute = useCallback(
    async (
      operation: NativeOperation,
      onAccepted?: (action: ActionView) => void,
      frozenCapabilityRevision?: string,
      frozenObjectRevision?: string,
      frozenRowRevision?: string,
      previousRevision?: string
    ): Promise<boolean> => {
      // 暂停/撤回只操作兔维斯尚未派发的本地项，不需要服务归属；重绑/恢复派发仍受门。
      const localOnly =
        (operation.kind === "set_outbox_paused" && operation.paused) ||
        operation.kind === "retract_outbox";
      if ((!bindingToken && !localOnly) || busyRef.current || anchor || historyIncomplete)
        return false;
      if (readPersistedIds(sessionId, windowIdentity) === null) {
        syncControlAnchors();
        return false;
      }
      const currentAnchor = storedAnchor(sessionId, readBindingToken, windowIdentity);
      if (currentAnchor !== null || readPersistedIds(sessionId, windowIdentity) === null) {
        syncControlAnchors();
        return false;
      }
      if (writeBlockedCode != null && !localOnly) return false;
      // I2：读取失败期间绑定令牌只是旧快照的附属——新派发类操作（rebind_outbox）
      // 双重禁止（另一道是按钮 disabled）；本地暂停/撤回与只读核对不受影响。
      if ((readFailed || loadError) && !localOnly) return false;
      // 纵深防御：提交前重验操作能力与目标项状态，防止异步/确认期间能力退化后仍写出。
      if (operation.kind === "prioritize_outbox" || operation.kind === "rebind_outbox") {
        if (latestContextRef.current.initialModeOnly) return false;
        const target = latestContextRef.current.items.find(
          (entry) => entry.actionId === operation.targetActionId
        );
        if (operation.kind === "prioritize_outbox" && permanentlyBlocked(target?.reasonCode))
          return false;
        if (
          operation.kind === "rebind_outbox" &&
          (!target ||
            target.attachmentCount !== 0 ||
            target.reasonCode === "previous_dispatch_manual_only")
        )
          return false;
        const applicable = target?.state === "queued";
        const isIdleSend =
          operation.kind === "prioritize_outbox" && operation.expectedState === "idle";
        if (
          isIdleSend &&
          (dispatchRefreshPending ||
            (target &&
              target.attachmentCount > 0 &&
              operationState(operationDecisions?.attachments, true, true) !== "enabled"))
        )
          return false;
        const decisionKey = isIdleSend ? "send" : operation.kind;
        const ready = operation.kind === "prioritize_outbox" ? snapshot?.paused !== true : true;
        if (operationState(operationDecisions?.[decisionKey], applicable, ready) !== "enabled") {
          return false;
        }
      }
      busyRef.current = true;
      setBusy(true);
      setError(false);
      setNoticeKey(null);
      const actionId = newNativeActionId();
      const epoch = loadEpoch.current;
      postingControls.add(actionId);
      if (!addControlAnchor(sessionId, actionId, readBindingToken, windowIdentity)) {
        postingControls.delete(actionId);
        busyRef.current = false;
        setBusy(false);
        setAnchor(storedAnchor(sessionId, readBindingToken, windowIdentity));
        setNoticeKey("mobile.openCodeNative.receipt.actionStorageUnavailable");
        setError(true);
        return false;
      }
      setAnchor(actionId);
      const recordConnectivity = beginActionConnectivity?.();
      try {
        const action = await submitOpenCodeAction(
          {
            actionId,
            sessionId,
            bindingToken: (localOnly ? readBindingToken : bindingToken) ?? "",
            operation,
          },
          undefined,
          undefined,
          windowIdentity,
          frozenCapabilityRevision,
          frozenObjectRevision,
          frozenRowRevision,
          previousRevision
        );
        if (loadEpoch.current === epoch) recordConnectivity?.(action.connectivityStages);
        settle(action, actionId, epoch);
        if (previousRevision && loadEpoch.current === epoch) onPreviousDispatchRefresh?.();
        const accepted =
          action.actionId === actionId &&
          loadEpoch.current === epoch &&
          (action.state === "confirmed" || action.state === "settled");
        if (accepted) onAccepted?.(action);
        return accepted;
      } catch (error) {
        if (loadEpoch.current === epoch && error instanceof ApiError)
          recordConnectivity?.(apiErrorConnectivityStages(error));
        const code = error instanceof ApiError ? nativeErrorCode(error) : null;
        if (error instanceof ApiError && error.status !== null && isDefiniteRefusal(code)) {
          // 派发前受控拒绝（含 B1 归属门）：后端在 reserve 之前就拒绝 ⇒ 确定没有写出，
          // 本次锚没有可核对的动作，必须清掉，不能显示“结果未知”把控制锁死。
          concludeControl(sessionId, actionId, windowIdentity);
          if (loadEpoch.current !== epoch) return false;
          setAnchor(storedAnchor(sessionId, readBindingToken, windowIdentity));
          setNoticeKey(nativeErrorKey(code) ?? "mobile.openCodeNative.outbox.readFailed");
          if (
            previousRevision &&
            error.status === 409 &&
            (code === "OC_ACTION_CONFLICT" || code === "OC_BINDING_STALE")
          ) {
            setNoticeKey("mobile.openCodeNative.previous.stale");
            onPreviousDispatchRefresh?.();
          } else if (isRevisionStaleError(error)) {
            void load();
          } else if (!localOnly && code) {
            onBindingRefusal?.(code);
          }
        } else {
          if (loadEpoch.current !== epoch) return false;
          // 网络异常/传输与响应类 409/未收录码：可能已写出，锚保留（只读核对）。
          setNoticeKey("mobile.openCodeNative.outbox.readFailed");
        }
        setError(true);
        return false;
      } finally {
        postingControls.delete(actionId);
        if (loadEpoch.current === epoch) {
          busyRef.current = false;
          setBusy(false);
          void load();
        }
      }
    },
    [
      anchor,
      beginActionConnectivity,
      bindingToken,
      historyIncomplete,
      load,
      loadError,
      onBindingRefusal,
      dispatchRefreshPending,
      onPreviousDispatchRefresh,
      operationDecisions,
      readBindingToken,
      readFailed,
      sessionId,
      settle,
      snapshot?.paused,
      syncControlAnchors,
      windowIdentity,
      writeBlockedCode,
    ]
  );
  const disabledLocal = busy || anchor !== null || historyIncomplete;
  const disabledNative =
    disabledLocal || bindingToken === null || writeBlockedCode != null || readFailed || loadError;
  const paused = snapshot?.paused === true;
  const disabledPrioritize =
    disabledNative ||
    dispatchRefreshPending ||
    paused ||
    loaded?.view !== dispatchView ||
    Boolean(previousDispatch && !previousDispatch.revision);
  const validControl = Boolean(
    readBindingToken?.trim() &&
    snapshot &&
    typeof snapshot.paused === "boolean" &&
    Number.isSafeInteger(snapshot.revision) &&
    snapshot.revision >= 0
  );
  useLayoutEffect(() => {
    if (!onOutboxControlChange) return;
    if (snapshot === null || !validControl) {
      onOutboxControlChange(null);
      return;
    }
    const hasQueued = snapshot.items.some(
      (item) => item.owner === "tuvis" && item.state === "queued"
    );
    const frozenRev = snapshot.revision;
    const frozenCap = capabilityRevision;
    onOutboxControlChange({
      paused: snapshot.paused,
      revision: frozenRev,
      fifoPending: snapshot.fifoPending || hasQueued,
      needsReview: Boolean(
        (hasQueued && (runtimeState === "idle" || runtimeState?.startsWith("idle:"))) ||
        anchor ||
        error ||
        loadError ||
        snapshot.items.some((item) => item.reasonCode && item.reasonCode !== "user_abandoned") ||
        snapshot.legacyItems?.length
      ),
      canPause: !snapshot.paused && !disabledLocal,
      readyDispatchView: !snapshot.paused && !disabledNative ? loaded?.view : undefined,
      canResume: snapshot.paused && !disabledLocal && !disabledNative,
      busy,
      toggle: () => {
        if (disabledLocal || (snapshot.paused && disabledNative)) return;
        void execute(
          {
            kind: "set_outbox_paused",
            paused: !snapshot.paused,
            expectedRevision: frozenRev,
          },
          undefined,
          frozenCap
        );
      },
    });
  }, [
    busy,
    capabilityRevision,
    disabledLocal,
    disabledNative,
    loaded?.view,
    runtimeState,
    anchor,
    error,
    loadError,
    dispatchView,
    execute,
    onOutboxControlChange,
    validControl,
    snapshot,
  ]);
  useEffect(() => {
    return () => {
      onOutboxControlChange?.(null);
    };
  }, [onOutboxControlChange]);
  const verify = async (actionId: string, controlsAnchor: boolean, isLegacy = false) => {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    setError(false);
    if (isLegacy) setLegacyError(false);
    const epoch = loadEpoch.current;
    try {
      const action = await verifyOpenCodeActionWithTimeout(actionId);
      // 持久发送项从 outbox 刷新，不能顺带清掉另一个本地控制动作的恢复锚。
      if (loadEpoch.current !== epoch) return;
      if (controlsAnchor) settle(action, actionId, epoch);
      else if (isConclusiveAction(action) || isUserAbandoned(action)) onReviewed?.(action);
    } catch (e) {
      if (loadEpoch.current === epoch) {
        if (
          controlsAnchor &&
          e instanceof ApiError &&
          e.status === 404 &&
          nativeErrorCode(e) === "OC_ACTION_NOT_FOUND"
        ) {
          setAnchorMissingOnServer(true);
          setNoticeKey("mobile.openCodeNative.outbox.anchorMissingReason");
        }
        setError(true);
        if (isLegacy) setLegacyError(true);
      }
    } finally {
      if (loadEpoch.current === epoch) {
        busyRef.current = false;
        setBusy(false);
        void load();
      }
    }
  };
  /** patch3 D2：死代际 acknowledged/unconfirmed 原生行的「确认终态未知并解锁重选」。
   *  确认框文案如实（结果最终未知；账本保留归档记录；不会自动重发）；后端对仍可
   *  核对的活代际行 fail-closed 拒绝 → 这里如实报错、行保持原状。 */
  const confirmUnknown = async (actionId: string) => {
    if (!confirmUnknownAllowed || busyRef.current) return;
    if (!window.confirm(i18n.t("mobile.openCodeNative.confirmUnknownHint"))) return;
    busyRef.current = true;
    setBusy(true);
    setError(false);
    const epoch = loadEpoch.current;
    try {
      const action = await confirmOpenCodeActionUnknown(actionId);
      if (loadEpoch.current !== epoch) return;
      if (action.state !== "unknown_confirmed" && action.state !== "confirmed") setError(true);
      else onReviewed?.(action);
    } catch {
      if (loadEpoch.current === epoch) setError(true);
    } finally {
      if (loadEpoch.current === epoch) {
        busyRef.current = false;
        setBusy(false);
        void load();
      }
    }
  };
  /** D25：队列区 `unconfirmed` / 孤儿 `not_sent` 行就地放弃核对或清理；收敛或 404 时同步清锚并刷新。 */
  const abandonNative = async (actionId: string, clearAnchor = false) => {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    setError(false);
    if (clearAnchor) setLegacyError(false);
    const epoch = loadEpoch.current;
    try {
      const action = await abandonUnconfirmedOpenCodeAction(actionId);
      if (loadEpoch.current !== epoch) return;
      const converged = isConclusiveAction(action) || isUserAbandoned(action);
      if (converged) {
        onReviewed?.(action);
        if (clearAnchor) {
          removeControlAnchor(sessionId, actionId, windowIdentity);
          setAnchorMissingOnServer(false);
          setAnchor(storedAnchor(sessionId, readBindingToken, windowIdentity));
          onLegacyActionResolved?.(actionId);
        }
      } else {
        setError(true);
        if (clearAnchor) setLegacyError(true);
      }
    } catch (e) {
      if (loadEpoch.current !== epoch) return;
      if (
        e instanceof ApiError &&
        e.status === 404 &&
        nativeErrorCode(e) === "OC_ACTION_NOT_FOUND"
      ) {
        if (clearAnchor) {
          removeControlAnchor(sessionId, actionId, windowIdentity);
          setAnchorMissingOnServer(false);
          setAnchor(storedAnchor(sessionId, readBindingToken, windowIdentity));
          onLegacyActionResolved?.(actionId);
        }
      } else {
        setError(true);
        if (clearAnchor) setLegacyError(true);
      }
    } finally {
      if (loadEpoch.current === epoch) {
        busyRef.current = false;
        setBusy(false);
        void load();
      }
    }
  };
  /** B10：旧版遗留 `queued` 行独立「撤回并取回草稿」（绝不调用 rebind_outbox）。 */
  const withdrawLegacyToDraft = async (actionId: string, attachmentCount: number) => {
    if (busyRef.current) return;
    const epoch = loadEpoch.current;
    const before = latestContextRef.current;
    if (
      attachmentCount > 0 &&
      !window.confirm(t("legacyWithdrawAttachmentWarning", { count: attachmentCount }))
    ) {
      return;
    }
    if (hasLocalDraft && !window.confirm(t("legacyWithdrawConfirmOverwrite"))) return;
    if (epoch !== loadEpoch.current || before !== latestContextRef.current) return;
    const commitDraft = onPrepareLegacyDraft?.();
    busyRef.current = true;
    setBusy(true);
    setError(false);
    setLegacyError(false);
    try {
      const result = await withdrawLegacyOutboxToDraft(sessionId, actionId);
      if (loadEpoch.current !== epoch) return;
      removeControlAnchor(sessionId, result.actionId, windowIdentity);
      setAnchorMissingOnServer(false);
      setAnchor(storedAnchor(sessionId, readBindingToken, windowIdentity));
      if (!result.draftText.trim()) {
        // 纯附件旧项仍可撤回、清锚，但没有可覆盖当前输入框的正文。
        onLegacyActionResolved?.(result.actionId);
      } else if (commitDraft) {
        commitDraft(result.actionId, result.draftText);
      } else {
        onLegacyDraftRecovered?.(result.actionId, result.draftText);
        onLegacyActionResolved?.(result.actionId);
      }
    } catch {
      if (loadEpoch.current === epoch) {
        setLegacyError(true);
        setError(true);
      }
    } finally {
      if (loadEpoch.current === epoch) {
        busyRef.current = false;
        setBusy(false);
        void load();
      }
    }
  };
  // B3（忙时队列可见性）：兔维斯拥有且尚未派发的本地项（queued / not_sent）**全部列出**，
  // 不再因「未暂停、无 reasonCode」把正常排队项过滤掉——连发 2 条必须能看到列表、
  // 暂停、单条撤回与插队入口。reasonCode / 孤儿文案照旧显示（原样保留）。
  //
  // 2026-11-22 用户口径（暂停并入发送区）：暂停不再有独立说明框——`pausedTitle` /
  // `scope` / 「恢复本地派发」整块删除；暂停状态只经 `onPausedChange` 上报给面板，
  // 由发送键体现（禁用 + 简短文案）。暂停期间本地待发项仍列在这里（可撤回）。
  const entries = snapshot?.items ?? [];
  /** B9 / B10：旧版遗留无逐窗绑定待处理项；同设备已放弃的 unconfirmed/acknowledged 不再滞留。 */
  const legacyItems = (snapshot?.legacyItems ?? []).filter(
    (item) =>
      !(
        item.isOwner &&
        (item.state === "unconfirmed" || item.state === "acknowledged") &&
        item.reasonCode === "user_abandoned"
      )
  );
  const legacyIds = new Set(legacyItems.map((item) => item.actionId));
  /** 本地待发（兔维斯仍在本地持有、尚未派发）：queued 与无理由裸孤儿 not_sent。
   *  带 reasonCode 的 not_sent 属于已撤回/已作废的终态墓碑（无可执行动作），不再滞留展示。 */
  const localAttention = entries.filter(
    (item) =>
      !legacyIds.has(item.actionId) &&
      item.owner === "tuvis" &&
      (item.state === "queued" || (item.state === "not_sent" && !item.reasonCode))
  );
  /** 结果未知的原生发送仍需只读核对；已受理/已确认及本设备已放弃不再列。 */
  const nativeAttention = entries.filter(
    (item) =>
      !legacyIds.has(item.actionId) &&
      item.owner === "native" &&
      !concludedActionIds?.has(item.actionId) &&
      (item.state === "unconfirmed" || item.state === "dispatching") &&
      item.reasonCode !== "user_abandoned"
  );
  // `loadError` 只在**本组件自己**能给出解释时才值得建框：`readFailed` 表示会话级读取
  // 失败已由面板统一解释，此时再建一个空外框只会多出一块没有内容的区域（复审 I-2）。
  // 暂停本身不再要求建框（它已在输入区体现）：已暂停但无任何条目/未决/错误时整块不渲染。
  const needsAttention =
    legacyItems.length > 0 ||
    localAttention.length > 0 ||
    nativeAttention.length > 0 ||
    anchor !== null ||
    historyIncomplete ||
    error ||
    legacyError ||
    (loadError && !readFailed);
  const showError = anchor === null && (error || (loadError && !readFailed));
  if (!needsAttention) return null;
  const t = (key: string, options?: Record<string, unknown>) =>
    i18n.t(`mobile.openCodeNative.outbox.${key}`, options);
  const controlLockReason =
    anchor !== null ? (anchorMissingOnServer ? t("anchorMissingReason") : t("unknown")) : null;
  return (
    <section
      data-testid="native-outbox"
      className="mb-3 space-y-2 rounded-lg border border-[var(--bd)] p-3 text-xs"
    >
      {/* 异常暂停态时保留恢复派发入口（与 OpenCodeNativePanel 弹窗口径一致）；
          未暂停时不展示「暂停派发」按钮。 */}
      {localAttention.length > 0 && validControl && snapshot?.paused === true && (
        <p data-testid="outbox-pause-line" className="flex flex-wrap items-center gap-2">
          <button
            type="button"
            data-testid="outbox-pause"
            disabled={disabledLocal || disabledNative}
            onClick={() =>
              void execute(
                {
                  kind: "set_outbox_paused",
                  paused: false,
                  expectedRevision: snapshot.revision,
                },
                undefined,
                capabilityRevision
              )
            }
            className="underline disabled:opacity-50"
          >
            {t("resume")}
          </button>
          <span className="text-[var(--mut)]">{t("pausedInline")}</span>
        </p>
      )}
      {historyIncomplete && (
        <p role="status" data-testid="outbox-history-incomplete">
          {t("historyIncomplete")}{" "}
          <button type="button" className="underline" onClick={syncControlAnchors}>
            {i18n.t("mobile.openCodeNative.retry")}
          </button>
        </p>
      )}
      {/* 暂停状态在输入区显示；
          暂停期间需要用户处理的本地待发项仍按下方列表呈现（可撤回）。 */}
      {/* 连接原因由会话级提示统一解释；队列仅显示本地控制的结果。 */}
      {showError && <p role="status">{noticeKey ? i18n.t(noticeKey) : t("readFailed")}</p>}
      {anchor && (
        <div data-testid="outbox-unknown">
          <span data-testid="outbox-lock-reason">{controlLockReason}</span>
          {error && !anchorMissingOnServer && <p role="status">{t("readFailed")}</p>}
          <button
            type="button"
            onClick={() => void verify(anchor, true)}
            disabled={busy}
            className="ml-2 underline"
          >
            {t("verify")}
          </button>
          <button
            type="button"
            data-testid="outbox-abandon-verification"
            disabled={busy}
            onClick={() => void abandonNative(anchor, true)}
            className="ml-2 underline"
          >
            {t("abandonVerification")}
          </button>
        </div>
      )}
      {/* B9 / B10：旧版遗留无逐窗绑定待处理项可见区（严禁隐藏旧行却在后台阻断重选）。 */}
      {legacyError && (
        <p role="status" data-testid="outbox-legacy-error" className="text-[var(--status-warn)]">
          {t("readFailed")}
        </p>
      )}
      {legacyItems.length > 0 && (
        <div data-testid="native-legacy-outbox" className="space-y-2">
          <h3 className="font-medium text-[var(--status-warn)]">{t("legacyTitle")}</h3>
          <p className="text-[var(--mut)]">{t("legacyHint")}</p>
          {legacyItems.some((item) => !item.isOwner && item.ownerRevoked) && (
            <p data-testid="outbox-legacy-revoked">
              {i18n.t("mobile.openCodeNative.archive.desktop")}
            </p>
          )}
          {legacyItems.some(
            (item) => !item.isOwner && item.ownerRevoked && item.liveDispatching
          ) && <p data-testid="outbox-legacy-live-dispatching">{t("legacyLiveDispatching")}</p>}
          {legacyItems.some((item) => !item.isOwner && !item.ownerRevoked) && (
            <p data-testid="outbox-legacy-other">{t("legacyOtherDeviceBlocking")}</p>
          )}
          {legacyItems
            .filter((item) => item.isOwner)
            .map((item) => {
              const label = item.textSummary.trim()
                ? queuePreview(item.textSummary.trim())
                : t("orphanNoText");
              return (
                <div
                  key={item.actionId}
                  data-testid={`outbox-legacy-${item.actionId}`}
                  className="composer-queue-row rounded border border-[var(--status-warn)]/40 bg-[var(--cb)] p-2"
                >
                  <div className="flex flex-wrap items-center gap-1.5">
                    <span className="min-w-0 flex-1 break-words">{label}</span>
                    {item.attachmentCount > 0 && (
                      <span
                        data-testid={`outbox-legacy-attachments-${item.actionId}`}
                        className="shrink-0 text-[10px] text-[var(--status-warn)]"
                      >
                        {t("attachments", { count: item.attachmentCount })}
                      </span>
                    )}
                    {item.paused && item.state === "queued" && (
                      <span className="shrink-0 text-[10px] text-[var(--status-warn)]">
                        {t("legacyPausedBadge")}
                      </span>
                    )}
                  </div>
                  <p className="mt-0.5 text-[var(--mut)]">{t(`states.${item.state}`)}</p>
                  <div className="mt-1 flex flex-wrap items-center gap-2">
                    {item.canWithdrawToDraft && item.state === "queued" && (
                      <button
                        type="button"
                        data-testid={`outbox-legacy-withdraw-${item.actionId}`}
                        disabled={busy}
                        onClick={() =>
                          void withdrawLegacyToDraft(item.actionId, item.attachmentCount)
                        }
                        className="underline disabled:opacity-50"
                      >
                        {t("legacyWithdrawToDraft")}
                      </button>
                    )}
                    {item.state === "not_sent" && !item.reasonCode && (
                      <button
                        type="button"
                        data-testid={`outbox-legacy-cleanup-${item.actionId}`}
                        disabled={busy}
                        onClick={() => void abandonNative(item.actionId, true)}
                        className="underline disabled:opacity-50"
                      >
                        {t("legacyCleanup")}
                      </button>
                    )}
                    {(item.state === "dispatching" ||
                      item.state === "unconfirmed" ||
                      item.state === "acknowledged") && (
                      <button
                        type="button"
                        data-testid={`outbox-legacy-verify-${item.actionId}`}
                        disabled={busy}
                        onClick={() => void verify(item.actionId, false, true)}
                        className="underline disabled:opacity-50"
                      >
                        {t("verify")}
                      </button>
                    )}
                    {(item.state === "unconfirmed" || item.state === "acknowledged") && (
                      <button
                        type="button"
                        data-testid={`outbox-legacy-abandon-${item.actionId}`}
                        disabled={busy}
                        onClick={() => void abandonNative(item.actionId, true)}
                        className="underline disabled:opacity-50"
                      >
                        {i18n.t("mobile.openCodeNative.unresolvedActions.abandon")}
                      </button>
                    )}
                  </div>
                </div>
              );
            })}
        </div>
      )}
      {/* B3：所有本地待发项（queued / not_sent）都列出，单条可撤回；暂停态下
          插队禁用（后端会拒绝），重绑仍可入队，恢复派发后插队重新可用。 */}
      {localAttention.length > 0 && <h3 className="font-medium">{t("pendingTitle")}</h3>}
      {localAttention.map((item, index) => {
        // 单行紧凑布局（对齐 Codex 队列行）：左侧位次、中间首行预览 + 字数、
        // 右侧动作按钮（shrink-0，永不被挤出屏幕）。
        const summary = item.textSummary.trim();
        const hasAttachments = item.state === "queued" && item.attachmentCount > 0;
        const attachmentLabel = t("attachments", { count: item.attachmentCount });
        const position = t("position", { n: index + 1 });
        const description = summary || (hasAttachments ? t("attachmentsOnly") : t("orphanNoText"));
        // 回填必须用完整原文：后端 120 字摘要会丢长消息正文。
        const reEditText = typeof item.text === "string" ? item.text : "";
        const isIdleState = (state?: string) =>
          state === "idle" || Boolean(state?.startsWith("idle:"));
        const isIdleMode = isIdleState(runtimeState);
        const rowRev = item.rowRevision ?? undefined;
        const decision = isIdleMode
          ? operationDecisions?.send
          : operationDecisions?.prioritize_outbox;
        const hasRequiredRevisions = isIdleMode
          ? Boolean(capabilityRevision && rowRev)
          : Boolean(capabilityRevision && objectRevision && rowRev);
        const attachmentsBlocked =
          hasAttachments &&
          operationState(operationDecisions?.attachments, true, true) !== "enabled";
        const prioritizeState = operationState(
          decision,
          true,
          !disabledPrioritize && hasRequiredRevisions && !attachmentsBlocked
        );
        const canEdit =
          onEditDraft !== undefined && item.state === "queued" && reEditText.trim() !== "";
        const rebindState = operationState(
          operationDecisions?.rebind_outbox,
          !initialModeOnly &&
            item.attachmentCount === 0 &&
            item.reasonCode !== "previous_dispatch_manual_only" &&
            item.state === "queued",
          !disabledNative
        );
        const hint = (reasonCode: string) => {
          const reason = queuedReasonKey(reasonCode);
          if (reason === "attachmentUnavailable" && disabledLocal) return t("attachmentRetained");
          if (reason !== "manualOnly" && reason !== "windowScopeShared" && reason !== "needsRebind")
            return t(reason);
          if (
            reason === "manualOnly" &&
            !initialModeOnly &&
            isIdleMode &&
            prioritizeState === "enabled"
          )
            return t(reason);
          const cause = t(reason === "manualOnly" ? "initialModeDraft" : reason);
          if (disabledLocal) return cause;
          if (reason === "needsRebind" && rebindState === "enabled")
            return t("rebindHint", { cause, rebind: t("rebind") });
          if (canEdit) return t("editTextHint", { cause, edit: t("reEdit") });
          return t("withdrawHint", { cause });
        };
        return (
          <div
            key={item.actionId}
            data-testid={`outbox-local-${item.actionId}`}
            className="composer-queue-row rounded bg-[var(--cb)] p-2"
          >
            <div className="flex flex-wrap items-center gap-1.5 text-xs">
              <span
                data-testid={`outbox-position-${item.actionId}`}
                className="shrink-0 text-[var(--status-warn)]"
              >
                {position}
              </span>
              {/* D-N5-2：孤儿待发项（门轮被中止、从未出网）没有冻结载荷，正文不可得——
                  摘要留空时以受控文案如实标注「正文未知」，不冒充原文。 */}
              {summary || reEditText.trim() ? (
                <>
                  <OpenCodeQueuePreview
                    itemRevision={rowRev}
                    snapshotRevision={snapshot?.revision}
                    source="outbox"
                    id={item.actionId}
                    position={position}
                    summary={summary}
                    text={reEditText}
                    unavailable={previewUnavailable || readFailed || loadError}
                  />
                  <span
                    data-testid={`outbox-length-${item.actionId}`}
                    className="shrink-0 text-[10px] text-[var(--mut)] tabular-nums opacity-70"
                  >
                    {reEditText.trim()
                      ? t("lengthChars", { n: [...reEditText].length })
                      : t("summaryOnly")}
                  </span>
                </>
              ) : (
                <span
                  data-testid={`outbox-preview-${item.actionId}`}
                  className={
                    previousDispatch
                      ? "min-w-0 basis-full truncate text-[var(--mut)]"
                      : "min-w-0 flex-1 truncate text-[var(--mut)]"
                  }
                >
                  {description}
                </span>
              )}
              {hasAttachments && <span className="text-[var(--mut)]">{attachmentLabel}</span>}
              {/* D-N5-2：排队项与无理由 not_sent 孤儿（从未出网）都可撤回；重绑仍只对
                  排队项开放（孤儿没有冻结载荷可重绑）。 */}
              {(item.state === "queued" || (item.state === "not_sent" && !item.reasonCode)) && (
                <>
                  {/* G3：分流空闲“立即发送”（expectedState=idle，普通 queue，不要求忙碌回合修订、
                      不弹打断确认）与运行中“插队”（expectedState=busy，原生 steer，必验三修订并先确认）。
                      暂停 / 状态未知 / 缺少必需修订依据一律置灰并说明原因，消除静默 return 死入口。 */}
                  {(() => {
                    if (
                      initialModeOnly ||
                      item.state !== "queued" ||
                      permanentlyBlocked(item.reasonCode)
                    )
                      return null;
                    // D24（2026-12-23 修订）：无可靠实时打断 steer 时隐藏非空闲态（运行中/未知态）
                    // 的「插队」按钮；仅保留空闲态的「立即发送」。
                    if (!SHOW_OPENCODE_STEER_CONTROLS && !isIdleMode) return null;
                    const isBusyMode =
                      runtimeState === "running" ||
                      (runtimeState === undefined && Boolean(objectRevision));
                    const isUnknownMode = !isIdleMode && !isBusyMode;
                    if (isUnknownMode) {
                      const anySupported =
                        operationDecisions?.prioritize_outbox?.compatibility === "supported" ||
                        operationDecisions?.send?.compatibility === "supported";
                      if (!anySupported) return null;
                      return (
                        <span className="inline-flex shrink-0 items-center gap-1">
                          <button
                            type="button"
                            data-testid={`outbox-prioritize-${item.actionId}`}
                            disabled
                            title={t("prioritizeStateUnknown")}
                            aria-describedby={`outbox-prioritize-reason-${item.actionId}`}
                            className="shrink-0 underline disabled:opacity-50"
                          >
                            {t("prioritize")}
                          </button>
                          <span
                            id={`outbox-prioritize-reason-${item.actionId}`}
                            className="text-[11px] text-[var(--mut)]"
                          >
                            {t("prioritizeStateUnknown")}
                          </span>
                        </span>
                      );
                    }
                    if (prioritizeState === "hidden") return null;
                    let disabledReason: string | undefined;
                    if (prioritizeState !== "enabled") {
                      if (paused) {
                        disabledReason = t("prioritizePaused");
                      } else if (attachmentsBlocked) {
                        disabledReason = t("attachmentsBlocked");
                      } else if (!hasRequiredRevisions) {
                        disabledReason = t("prioritizeMissingRevision");
                      }
                    }
                    return (
                      <span className="inline-flex max-w-full flex-wrap items-center gap-1">
                        <button
                          type="button"
                          data-testid={`outbox-prioritize-${item.actionId}`}
                          disabled={prioritizeState !== "enabled"}
                          title={disabledReason}
                          aria-describedby={
                            disabledReason ? `outbox-prioritize-reason-${item.actionId}` : undefined
                          }
                          onClick={() => {
                            if (prioritizeState !== "enabled") return;
                            const frozenEpoch = loadEpoch.current;
                            const frozenSessionId = sessionId;
                            const frozenWindowIdentity = windowIdentity;
                            const frozenBindingToken = bindingToken;
                            const frozenCapRev = capabilityRevision;
                            const frozenObjRev = objectRevision;
                            const frozenRowRev = rowRev;
                            const frozenActionId = item.actionId;
                            if (!frozenCapRev || !frozenRowRev) return;
                            if (isIdleMode) {
                              const previousRevision = previousDispatch?.revision;
                              if (previousDispatch) {
                                const before = latestContextRef.current;
                                if (
                                  !previousDispatch.confirm(
                                    i18n.t("mobile.openCodeNative.previous.confirmRow", {
                                      position,
                                      summary: description,
                                      attachments: attachmentLabel,
                                    })
                                  ) ||
                                  before !== latestContextRef.current ||
                                  loadEpoch.current !== frozenEpoch
                                )
                                  return;
                              }
                              void execute(
                                {
                                  kind: "prioritize_outbox",
                                  targetActionId: frozenActionId,
                                  expectedState: "idle",
                                },
                                undefined,
                                frozenCapRev,
                                undefined,
                                frozenRowRev,
                                previousRevision
                              );
                              return;
                            }
                            if (!frozenObjRev) return;
                            if (
                              !window.confirm(
                                i18n.t("mobile.openCodeNative.outbox.confirmPrioritize", {
                                  summary: item.textSummary,
                                })
                              )
                            ) {
                              return;
                            }
                            // 确认弹窗期间若切窗、切绑定、原行更新、切回合或变为空闲：取消操作，不改投新对象。
                            const latest = latestContextRef.current;
                            if (
                              loadEpoch.current !== frozenEpoch ||
                              latest.sessionId !== frozenSessionId ||
                              latest.windowIdentity !== frozenWindowIdentity ||
                              latest.bindingToken !== frozenBindingToken ||
                              latest.capabilityRevision !== frozenCapRev ||
                              latest.objectRevision !== frozenObjRev ||
                              isIdleState(latest.runtimeState)
                            ) {
                              return;
                            }
                            const latestItem = latest.items.find(
                              (entry) => entry.actionId === frozenActionId
                            );
                            if (
                              !latestItem ||
                              latestItem.state !== "queued" ||
                              latestItem.text !== item.text ||
                              latestItem.attachmentCount !== item.attachmentCount ||
                              latestItem.reasonCode !== item.reasonCode ||
                              (latestItem.rowRevision ?? undefined) !== frozenRowRev
                            ) {
                              return;
                            }
                            void execute(
                              {
                                kind: "prioritize_outbox",
                                targetActionId: frozenActionId,
                                expectedState: "busy",
                              },
                              undefined,
                              frozenCapRev,
                              frozenObjRev,
                              frozenRowRev
                            );
                          }}
                          className="shrink-0 underline disabled:opacity-50"
                        >
                          {isIdleMode && previousDispatch?.revision && prioritizeState === "enabled"
                            ? t("confirmSelected")
                            : isIdleMode
                              ? t("prioritize")
                              : t("prioritizeInterrupt")}
                        </button>
                        {disabledReason && (
                          <span
                            id={`outbox-prioritize-reason-${item.actionId}`}
                            className="text-[11px] text-[var(--mut)]"
                          >
                            {disabledReason}
                          </span>
                        )}
                      </span>
                    );
                  })()}
                  {/* 重新编辑：面板先做草稿防覆盖确认（返回 null = 用户取消，不撤回），
                      确认后撤回本条；只有撤回**确定已受理**才回填草稿并聚焦，
                      未确认/被拒 → 不回填，原项保留。 */}
                  {canEdit && (
                    <button
                      type="button"
                      data-testid={`outbox-reedit-${item.actionId}`}
                      disabled={disabledLocal}
                      onClick={() => {
                        const frozenEpoch = loadEpoch.current;
                        const frozenSessionId = sessionId;
                        const frozenWindowIdentity = windowIdentity;
                        const frozenBindingToken = bindingToken;
                        const frozenActionId = item.actionId;
                        const frozenCapRev = capabilityRevision;
                        const frozenRowRev = item.rowRevision ?? undefined;
                        const before = latestContextRef.current;
                        if (
                          hasAttachments &&
                          !window.confirm(
                            t("legacyWithdrawAttachmentWarning", { count: item.attachmentCount })
                          )
                        )
                          return;
                        if (before !== latestContextRef.current) return;
                        const commit = onEditDraft(reEditText);
                        if (commit === null || before !== latestContextRef.current) return;
                        const latest = latestContextRef.current;
                        if (
                          loadEpoch.current !== frozenEpoch ||
                          latest.sessionId !== frozenSessionId ||
                          latest.windowIdentity !== frozenWindowIdentity ||
                          latest.bindingToken !== frozenBindingToken ||
                          latest.capabilityRevision !== frozenCapRev
                        ) {
                          return;
                        }
                        const latestItem = latest.items.find(
                          (entry) => entry.actionId === frozenActionId
                        );
                        if (
                          !latestItem ||
                          latestItem.state !== "queued" ||
                          latestItem.text !== item.text ||
                          latestItem.attachmentCount !== item.attachmentCount ||
                          latestItem.reasonCode !== item.reasonCode ||
                          (latestItem.rowRevision ?? undefined) !== frozenRowRev
                        ) {
                          return;
                        }
                        void execute(
                          {
                            kind: "retract_outbox",
                            targetActionId: frozenActionId,
                          },
                          undefined,
                          frozenCapRev,
                          undefined,
                          frozenRowRev
                        ).then((accepted) => {
                          // 撤回确定已受理才回填；未确认/被拒不回填（原项保留）。
                          if (accepted) commit();
                        });
                      }}
                      className="shrink-0 underline disabled:opacity-50"
                    >
                      {t("reEdit")}
                    </button>
                  )}
                  <button
                    type="button"
                    data-testid={`outbox-retract-${item.actionId}`}
                    disabled={disabledLocal}
                    onClick={() => {
                      const epoch = loadEpoch.current;
                      if (
                        hasAttachments &&
                        !window.confirm(
                          t("withdrawAttachments", {
                            count: item.attachmentCount,
                            position,
                            summary: description,
                          })
                        )
                      )
                        return;
                      if (
                        epoch !== loadEpoch.current ||
                        latestContextRef.current.items.find(
                          (entry) => entry.actionId === item.actionId
                        ) !== item
                      )
                        return;
                      void execute(
                        { kind: "retract_outbox", targetActionId: item.actionId },
                        undefined,
                        capabilityRevision,
                        undefined,
                        item.rowRevision ?? undefined
                      );
                    }}
                    className="shrink-0 underline disabled:opacity-50"
                  >
                    {t("retract")}
                  </button>
                  {(() => {
                    if (rebindState === "hidden") return null;
                    return (
                      <button
                        type="button"
                        data-testid={`outbox-rebind-${item.actionId}`}
                        disabled={rebindState !== "enabled"}
                        onClick={() => {
                          if (rebindState !== "enabled") return;
                          const frozenEpoch = loadEpoch.current;
                          const frozenSessionId = sessionId;
                          const frozenWindowIdentity = windowIdentity;
                          const frozenBindingToken = bindingToken;
                          const frozenCapRev = capabilityRevision;
                          const frozenRowRev = item.rowRevision ?? undefined;
                          const frozenActionId = item.actionId;
                          if (
                            !window.confirm(
                              i18n.t("mobile.openCodeNative.outbox.confirmRebind", {
                                summary: item.textSummary,
                              })
                            )
                          ) {
                            return;
                          }
                          const latest = latestContextRef.current;
                          if (
                            loadEpoch.current !== frozenEpoch ||
                            latest.sessionId !== frozenSessionId ||
                            latest.windowIdentity !== frozenWindowIdentity ||
                            latest.bindingToken !== frozenBindingToken ||
                            latest.capabilityRevision !== frozenCapRev
                          ) {
                            return;
                          }
                          const latestItem = latest.items.find(
                            (entry) => entry.actionId === frozenActionId
                          );
                          if (
                            !latestItem ||
                            latestItem.state !== "queued" ||
                            latestItem.text !== item.text ||
                            latestItem.attachmentCount !== item.attachmentCount ||
                            latestItem.reasonCode !== item.reasonCode ||
                            (latestItem.rowRevision ?? undefined) !== frozenRowRev
                          ) {
                            return;
                          }
                          void execute(
                            { kind: "rebind_outbox", targetActionId: frozenActionId },
                            undefined,
                            frozenCapRev,
                            undefined,
                            frozenRowRev
                          );
                        }}
                        className="shrink-0 underline disabled:opacity-50"
                      >
                        {t("rebind")}
                      </button>
                    );
                  })()}
                </>
              )}
            </div>
            {item.reasonCode && item.state === "queued" && (
              <p className="mt-0.5 text-[var(--status-warn)]">{hint(item.reasonCode)}</p>
            )}
          </div>
        );
      })}
      {/* 原生侧只剩**结果未知/仍在派发**需要用户核对的动作；已受理与已确认属正常
          流转，进入正式记录后由正文呈现，这里不再列（R3-slim）。 */}
      {nativeAttention.map((item) => (
        <div
          key={item.actionId}
          data-testid={`outbox-native-${item.actionId}`}
          className="composer-queue-row rounded bg-[var(--cb)] p-2"
        >
          <p className="break-words">{item.textSummary}</p>
          <p className="text-[var(--mut)]">{t(`states.${item.state}`)}</p>
          <button
            type="button"
            data-testid={`outbox-verify-${item.actionId}`}
            aria-label={`${t("verify")}: ${item.textSummary}`}
            disabled={busy}
            onClick={() => void verify(item.actionId, false)}
            className="mt-1 underline disabled:opacity-50"
          >
            {t("verify")}
          </button>
          {item.state === "unconfirmed" && (
            <button
              type="button"
              data-testid={`outbox-abandon-${item.actionId}`}
              aria-label={`${i18n.t("mobile.openCodeNative.unresolvedActions.abandon")}: ${item.textSummary}`}
              disabled={busy}
              onClick={() => void abandonNative(item.actionId)}
              className="mt-1 ml-2 underline disabled:opacity-50"
            >
              {i18n.t("mobile.openCodeNative.unresolvedActions.abandon")}
            </button>
          )}
          {confirmUnknownAllowed && item.state === "unconfirmed" && (
            <button
              type="button"
              data-testid={`outbox-confirm-unknown-${item.actionId}`}
              aria-label={`${i18n.t("mobile.openCodeNative.confirmUnknown")}: ${item.textSummary}`}
              disabled={busy}
              onClick={() => void confirmUnknown(item.actionId)}
              className="mt-1 ml-2 underline disabled:opacity-50"
            >
              {i18n.t("mobile.openCodeNative.confirmUnknown")}
            </button>
          )}
        </div>
      ))}
    </section>
  );
}
