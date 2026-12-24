import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import i18n from "@/i18n";
import { ApiError } from "./api";
import { queuePreview } from "./queuePreview";
import {
  abandonUnconfirmedOpenCodeAction,
  confirmOpenCodeActionUnknown,
  fetchNativeOutbox,
  isConclusiveAction,
  isDefiniteRefusal,
  isRevisionStaleError,
  nativeErrorCode,
  nativeErrorKey,
  newNativeActionId,
  readOpenCodeAction,
  submitOpenCodeAction,
  verifyOpenCodeActionWithTimeout,
  type ActionView,
  type NativeOperation,
  type OutboxSnapshot,
} from "./opencodeNativeApi";
import { operationState, type OperationDecision } from "./opencodeOperationState";

/** 将本地排队项的后端原因码映射为国际化文案键。 */
function queuedReasonKey(reasonCode: string): string {
  switch (reasonCode) {
    case "OC_BINDING_STALE":
      return "needsRebind";
    case "OC_ATTACHMENT_REFUSED":
      return "attachmentUnavailable";
    case "OC_ACTION_CONFLICT":
      return "waitingPreviousTurn";
    case "OC_GENERATION_MISMATCH":
      return "generationMismatch";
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
      (id) => !known?.has(id) || known.get(id) === binding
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
    removed.delete(id);
    if (!removed.size) removedControls.delete(scope);
  } catch {
    /* 读取或写入失败时保留内存删除标记，不覆盖未知历史 */
  }
  notifyControls(sessionId, windowIdentity);
}

/** 所有者分列。未知动作只核对。本地暂停态经 `onPausedChange` 上报给面板
 *  （暂停由输入区呈现，队列区不重复提示）。 */
// 仅控制按钮可见性，不关闭原生 steer / prioritize 接口。
export const SHOW_OPENCODE_STEER_CONTROLS = false;

export default function OpenCodeNativeQueue({
  sessionId,
  bindingToken,
  readBindingToken = bindingToken,
  confirmUnknownAllowed = false,
  refreshKey,
  windowIdentity,
  capabilityRevision,
  objectRevision,
  runtimeState,
  operationDecisions,
  onOutboxControlChange,
  writeBlockedCode,
  readFailed = false,
  onBindingRefusal,
  onPausedChange,
  onEditDraft,
}: Props) {
  const [snapshot, setSnapshot] = useState<OutboxSnapshot | null>(null);
  const [error, setError] = useState(false);
  const [loadError, setLoadError] = useState(false);
  const [busy, setBusy] = useState(false);
  const [anchor, setAnchor] = useState<string | null>(() =>
    storedAnchor(sessionId, readBindingToken, windowIdentity)
  );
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
    items: snapshot?.items ?? [],
  });
  useLayoutEffect(() => {
    loadEpoch.current += 1;
    setSnapshot(null);
    setLoadError(false);
    syncControlAnchors();
    busyRef.current = false;
    setBusy(false);
    setError(false);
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
      items: snapshot?.items ?? [],
    };
  });
  const load = useCallback(
    async (signal?: AbortSignal) => {
      if (!readBindingToken) return;
      const epoch = loadEpoch.current;
      try {
        const value = await fetchNativeOutbox(sessionId, signal, readBindingToken, windowIdentity);
        if (!signal?.aborted && loadEpoch.current === epoch && value.sessionId === sessionId) {
          setSnapshot((previous) =>
            previous && previous.revision > value.revision ? previous : value
          );
          setLoadError(false);
        }
      } catch {
        if (!signal?.aborted && loadEpoch.current === epoch) setLoadError(true);
      }
    },
    [sessionId, readBindingToken, windowIdentity]
  );
  const settle = useCallback(
    (action: ActionView, actionId: string, epoch: number) => {
      if (action.actionId !== actionId) return;
      if (isConclusiveAction(action) || action.state === "queued") {
        removeControlAnchor(sessionId, actionId, windowIdentity);
        if (loadEpoch.current !== epoch) return false;
        setAnchor(storedAnchor(sessionId, readBindingToken, windowIdentity));
        if (action.state === "not_accepted" || action.state === "not_sent") {
          setNoticeKey("mobile.openCodeNative.outbox.controlRejected");
          setError(true);
        }
      }
    },
    [sessionId, readBindingToken, windowIdentity]
  );
  useEffect(() => {
    const onChange = (event: Event) => {
      if ((event as CustomEvent<string>).detail === controlScopeKey(sessionId, windowIdentity))
        syncControlAnchors();
    };
    globalThis.addEventListener?.(CONTROL_ANCHOR_CHANGED, onChange);
    return () => globalThis.removeEventListener?.(CONTROL_ANCHOR_CHANGED, onChange);
  }, [sessionId, windowIdentity, syncControlAnchors]);
  useEffect(() => {
    const controller = new AbortController();
    void load(controller.signal);
    const timer = setInterval(() => void load(controller.signal), 2000);
    return () => {
      controller.abort();
      clearInterval(timer);
    };
  }, [load, refreshKey]);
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
      frozenRowRevision?: string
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
        const target = latestContextRef.current.items.find(
          (entry) => entry.actionId === operation.targetActionId
        );
        const applicable = target?.state === "queued";
        const isIdleSend =
          operation.kind === "prioritize_outbox" && operation.expectedState === "idle";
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
          frozenRowRevision
        );
        settle(action, actionId, epoch);
        const accepted =
          action.actionId === actionId &&
          isConclusiveAction(action) &&
          action.state !== "not_sent" &&
          action.state !== "not_accepted";
        if (accepted) onAccepted?.(action);
        return accepted;
      } catch (error) {
        const code = error instanceof ApiError ? nativeErrorCode(error) : null;
        if (error instanceof ApiError && error.status !== null && isDefiniteRefusal(code)) {
          // 派发前受控拒绝（含 B1 归属门）：后端在 reserve 之前就拒绝 ⇒ 确定没有写出，
          // 本次锚没有可核对的动作，必须清掉，不能显示“结果未知”把控制锁死。
          removeControlAnchor(sessionId, actionId, windowIdentity);
          if (loadEpoch.current !== epoch) return false;
          setAnchor(storedAnchor(sessionId, readBindingToken, windowIdentity));
          setNoticeKey(nativeErrorKey(code) ?? "mobile.openCodeNative.outbox.readFailed");
          if (isRevisionStaleError(error)) {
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
      bindingToken,
      historyIncomplete,
      load,
      loadError,
      onBindingRefusal,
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
  const disabledPrioritize = disabledNative || paused;
  useEffect(() => {
    if (!onOutboxControlChange) return;
    if (snapshot === null) {
      onOutboxControlChange(null);
      return;
    }
    const frozenRev = snapshot.revision;
    const frozenCap = capabilityRevision;
    onOutboxControlChange({
      paused: snapshot.paused,
      revision: frozenRev,
      canPause: !snapshot.paused && !disabledLocal,
      canResume: snapshot.paused && !disabledLocal && !disabledNative,
      busy,
      toggle: () => {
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
    execute,
    onOutboxControlChange,
    snapshot,
  ]);
  useEffect(() => {
    return () => {
      onOutboxControlChange?.(null);
    };
  }, [onOutboxControlChange]);
  const verify = async (actionId: string, controlsAnchor: boolean) => {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    setError(false);
    const epoch = loadEpoch.current;
    try {
      const action = await verifyOpenCodeActionWithTimeout(actionId);
      // 持久发送项从 outbox 刷新，不能顺带清掉另一个本地控制动作的恢复锚。
      if (controlsAnchor) settle(action, actionId, epoch);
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
  /** D25：队列区 `unconfirmed` 行就地「放弃本次核对」。成功或 404 时刷新列表，失败则提示错误；不重发。 */
  const abandonNative = async (actionId: string) => {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    setError(false);
    const epoch = loadEpoch.current;
    try {
      const action = await abandonUnconfirmedOpenCodeAction(actionId);
      if (loadEpoch.current !== epoch) return;
      const converged =
        isConclusiveAction(action) ||
        (action.state === "not_sent" && Boolean(action.reasonCode)) ||
        ((action.state === "unconfirmed" || action.state === "acknowledged") &&
          action.reasonCode === "user_abandoned");
      if (!converged) setError(true);
    } catch (e) {
      if (loadEpoch.current !== epoch) return;
      if (!(e instanceof ApiError && e.status === 404)) setError(true);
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
  /** 本地待发（兔维斯仍在本地持有、尚未派发）：queued 与无理由裸孤儿 not_sent。
   *  带 reasonCode 的 not_sent 属于已撤回/已作废的终态墓碑（无可执行动作），不再滞留展示。 */
  const localAttention = entries.filter(
    (item) =>
      item.owner === "tuvis" &&
      (item.state === "queued" || (item.state === "not_sent" && !item.reasonCode))
  );
  /** 结果未知的原生发送仍需只读核对；已受理/已确认及本设备已放弃不再列。 */
  const nativeAttention = entries.filter(
    (item) =>
      item.owner === "native" &&
      (item.state === "unconfirmed" || item.state === "dispatching") &&
      item.reasonCode !== "user_abandoned"
  );
  // `loadError` 只在**本组件自己**能给出解释时才值得建框：`readFailed` 表示会话级读取
  // 失败已由面板统一解释，此时再建一个空外框只会多出一块没有内容的区域（复审 I-2）。
  // 暂停本身不再要求建框（它已在输入区体现）：已暂停但无任何条目/未决/错误时整块不渲染。
  const needsAttention =
    localAttention.length > 0 ||
    nativeAttention.length > 0 ||
    anchor !== null ||
    historyIncomplete ||
    error ||
    (loadError && !readFailed);
  const showError = anchor === null && (error || (loadError && !readFailed));
  if (!needsAttention) return null;
  const t = (key: string, options?: Record<string, unknown>) =>
    i18n.t(`mobile.openCodeNative.outbox.${key}`, options);
  return (
    <section
      data-testid="native-outbox"
      className="mb-3 space-y-2 rounded-lg border border-[var(--bd)] p-3 text-xs"
    >
      {/* 异常暂停态时保留恢复派发入口（与 OpenCodeNativePanel 弹窗口径一致）；
          未暂停时不展示「暂停派发」按钮。 */}
      {localAttention.length > 0 && snapshot?.paused === true && (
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
          <span>{t("unknown")}</span>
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
            onClick={() => {
              removeControlAnchor(sessionId, anchor, windowIdentity);
              setAnchor(storedAnchor(sessionId, readBindingToken, windowIdentity));
            }}
            className="ml-2 underline"
          >
            {t("abandonVerification")}
          </button>
        </div>
      )}
      {/* B3：所有本地待发项（queued / not_sent）都列出，单条可撤回；暂停态下
          插队禁用（后端会拒绝），重绑仍可入队，恢复派发后插队重新可用。 */}
      {localAttention.length > 0 && <h3 className="font-medium">{t("pendingTitle")}</h3>}
      {localAttention.map((item, index) => {
        // 单行紧凑布局（对齐 Codex 队列行）：左侧位次、中间首行预览 + 字数、
        // 右侧动作按钮（shrink-0，永不被挤出屏幕）。
        const summary = item.textSummary.trim();
        // 回填必须用完整原文：后端 120 字摘要会丢长消息正文。
        const reEditText = item.text ?? item.textSummary;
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
                {t("position", { n: index + 1 })}
              </span>
              {/* D-N5-2：孤儿待发项（门轮被中止、从未出网）没有冻结载荷，正文不可得——
                  摘要留空时以受控文案如实标注「正文未知」，不冒充原文。 */}
              {summary ? (
                <>
                  <span
                    data-testid={`outbox-preview-${item.actionId}`}
                    title={summary}
                    className="min-w-0 flex-1 truncate text-[var(--mut)]"
                  >
                    {queuePreview(summary)}
                  </span>
                  <span
                    data-testid={`outbox-length-${item.actionId}`}
                    className="shrink-0 text-[10px] text-[var(--mut)] tabular-nums opacity-70"
                  >
                    {t("lengthChars", { n: [...summary].length })}
                  </span>
                </>
              ) : (
                <span
                  data-testid={`outbox-preview-${item.actionId}`}
                  className="min-w-0 flex-1 truncate text-[var(--mut)]"
                >
                  {t("orphanNoText")}
                </span>
              )}
              {/* D-N5-2：排队项与无理由 not_sent 孤儿（从未出网）都可撤回；重绑仍只对
                  排队项开放（孤儿没有冻结载荷可重绑）。 */}
              {(item.state === "queued" || (item.state === "not_sent" && !item.reasonCode)) && (
                <>
                  {/* G3：分流空闲“立即发送”（expectedState=idle，普通 queue，不要求忙碌回合修订、
                      不弹打断确认）与运行中“插队”（expectedState=busy，原生 steer，必验三修订并先确认）。
                      暂停 / 状态未知 / 缺少必需修订依据一律置灰并说明原因，消除静默 return 死入口。 */}
                  {(() => {
                    if (item.state !== "queued") return null;
                    const isIdleState = (state?: string) =>
                      state === "idle" || Boolean(state?.startsWith("idle:"));
                    const isIdleMode = isIdleState(runtimeState);
                    // D24（2026-12-23 修订）：无可靠实时打断 steer 时隐藏非空闲态（运行中/未知态）
                    // 的「插队」按钮；仅保留空闲态的「立即发送」。
                    if (!SHOW_OPENCODE_STEER_CONTROLS && !isIdleMode) return null;
                    const isBusyMode =
                      runtimeState === "running" ||
                      (runtimeState === undefined && Boolean(objectRevision));
                    const isUnknownMode = !isIdleMode && !isBusyMode;
                    const rowRev = item.rowRevision ?? undefined;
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
                    const decision = isIdleMode
                      ? operationDecisions?.send
                      : operationDecisions?.prioritize_outbox;
                    const hasRequiredRevisions = isIdleMode
                      ? Boolean(capabilityRevision && rowRev)
                      : Boolean(capabilityRevision && objectRevision && rowRev);
                    const prioritizeState = operationState(
                      decision,
                      true,
                      !disabledPrioritize && hasRequiredRevisions
                    );
                    if (prioritizeState === "hidden") return null;
                    let disabledReason: string | undefined;
                    if (prioritizeState !== "enabled") {
                      if (paused) {
                        disabledReason = t("prioritizePaused");
                      } else if (!hasRequiredRevisions) {
                        disabledReason = t("prioritizeMissingRevision");
                      }
                    }
                    return (
                      <span className="inline-flex shrink-0 items-center gap-1">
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
                              void execute(
                                {
                                  kind: "prioritize_outbox",
                                  targetActionId: frozenActionId,
                                  expectedState: "idle",
                                },
                                undefined,
                                frozenCapRev,
                                undefined,
                                frozenRowRev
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
                          {isIdleMode ? t("prioritize") : t("prioritizeInterrupt")}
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
                  {onEditDraft !== undefined &&
                    item.state === "queued" &&
                    reEditText.trim() !== "" && (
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
                          const commit = onEditDraft(reEditText);
                          if (commit === null) return;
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
                    onClick={() =>
                      void execute(
                        { kind: "retract_outbox", targetActionId: item.actionId },
                        undefined,
                        capabilityRevision,
                        undefined,
                        item.rowRevision ?? undefined
                      )
                    }
                    className="shrink-0 underline disabled:opacity-50"
                  >
                    {t("retract")}
                  </button>
                  {(() => {
                    const rebindState = operationState(
                      operationDecisions?.rebind_outbox,
                      item.state === "queued",
                      !disabledNative
                    );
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
              <p className="mt-0.5 text-[var(--status-warn)]">
                {t(queuedReasonKey(item.reasonCode))}
              </p>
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
