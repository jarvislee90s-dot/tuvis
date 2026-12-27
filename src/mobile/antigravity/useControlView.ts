import { draftTraceReason, type AgyTrace } from "./trace";
import { ApiError } from "../api";
import { parseOperations, operationKeys, type OperationStatus } from "./operationStatus";
import { confirmCheckScope } from "./markers";
import { restoreChecks, clearPendingDrafts } from "./pendingDrafts";
import { useLayoutEffect, useMemo, useRef, useState } from "react";
import { currentPairingEpoch } from "../pairing-epoch";
import {
  consistentOperations,
  sendRefusal,
  fetchAgyView,
  revoked,
  targetHidden,
  type ControlView,
} from "./api";

const RETRY_INTERVAL_MS = 15000;

// 诊断编号每次读取都会变化，仅实际资格变化使授权失效。
function decisionSignature(status?: OperationStatus) {
  return (
    status &&
    operationKeys.map((key) => {
      const op = status[key];
      return op && [op.availability, op.reasonCode, op.recovery];
    })
  );
}
type FailureReason = "unavailable" | "request_failed" | "invalid_response" | "request_timeout";

// 正文换代时立即撤销写资格，保留同会话的展示树直到新票到达。
// 前台只读/失败/忙/待核对每 15s 串行重取；只读/失败态 focus/visible/online 立即核对；
// 不解除恢复锁存，票据期限与 8s 超时保留。
export function useControlView(
  declaration: ControlView | undefined,
  epoch: number,
  expire: (retry?: boolean, structured?: boolean) => void,
  refreshToken?: number,
  trace?: AgyTrace,
  bodyChecked = true,
  readStatus?: OperationStatus,
  refreshTrace?: AgyTrace
) {
  const [result, setResult] = useState<{
    source: { signature: string | undefined; epoch: number };
    view: ControlView;
    renderTrace?: AgyTrace;
  }>();
  const evaluatedTrace = useRef<AgyTrace | undefined>(undefined);
  const [failure, setFailure] = useState<{
    source: typeof source;
    reason: FailureReason;
    renderTrace?: AgyTrace;
  }>();
  const [refusal, setRefusal] = useState<{
    source: typeof source;
    reason: ReturnType<typeof sendRefusal>;
  }>();
  const [checking, setChecking] = useState(false);
  const [focusRequired, setFocusRequired] = useState(false);
  const [retryTick, setRetryTick] = useState(0);
  const periodic = useRef(false);
  const blurred = useRef(document.hidden);
  const declarationKey = declaration
    ? `${declaration.hostId}|${declaration.sessionId}|${declaration.form}`
    : undefined;
  // 只有影响资格/票据的内容变化才触发重新核验；普通正文刷新产生的新对象同签名不中止在途请求。
  const declarationSignature = declaration
    ? JSON.stringify([
        declaration.hostId,
        declaration.sessionId,
        declaration.form,
        declaration.binding ?? null,
        declaration.draftScope ?? null,
        declaration.phase,
        declaration.turn ?? null,
        declaration.allowed,
        declaration.sendState ?? null,
        declaration.viewId ?? null,
        decisionSignature(declaration.operationStatus),
        decisionSignature(readStatus),
        declaration.reason ?? null,
        declaration.checkScope ?? null,
        declaration.outbox?.revision ?? null,
        declaration.currentMode ?? null,
        declaration.modeRevision ?? null,
        declaration.pending?.id ?? null,
        declaration.pending?.revision ?? null,
      ])
    : undefined;
  // 同一个签名经过 A → B → A 也是新一次授权。普通刷新仍沿用当前对象和请求。
  const source = useMemo(
    () => ({ signature: declarationSignature, epoch }),
    [declarationSignature, epoch]
  );
  const declarationRef = useRef(declaration);
  const expireRef = useRef(expire);
  useLayoutEffect(() => {
    declarationRef.current = declaration;
    expireRef.current = expire;
  });
  const requestRefreshRef = useRef<() => void>(() => {});
  const previousRefreshToken = useRef(refreshToken);
  const pendingTrace = useRef<AgyTrace | undefined>(undefined);
  useLayoutEffect(() => {
    if (previousRefreshToken.current === refreshToken) return;
    previousRefreshToken.current = refreshToken;
    // 手动重查与正文同时发起，不能借用上一页已加载正文的编号。
    if (!document.hidden && navigator.onLine !== false) pendingTrace.current = refreshTrace;
    requestRefreshRef.current();
  }, [refreshToken, refreshTrace]);
  const retryTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const activeRequestRef = useRef<AbortController | null>(null);
  const pendingRefreshRef = useRef(false);
  const genRef = useRef(0);

  useLayoutEffect(() => {
    const abortInflight = () => {
      clearTimeout(retryTimerRef.current);
      activeRequestRef.current?.abort();
      activeRequestRef.current = null;
      pendingRefreshRef.current = false;
      pendingTrace.current = undefined;
      setChecking(false);
    };
    // 网络恢复 / 焦点恢复 / 定时器共享同一调度入口：在途时只登记一次待刷新，
    // 不重复中止同一目标正在进行的资格核验；空闲时统一经 retryTick 触发单一请求。
    const requestRefresh = () => {
      if (document.hidden || navigator.onLine === false) return;
      if (blurred.current && document.hasFocus()) blurred.current = false;
      setFocusRequired(blurred.current);
      if (activeRequestRef.current) {
        pendingRefreshRef.current = true;
        return;
      }
      periodic.current = false;
      setRetryTick((n) => n + 1);
    };
    requestRefreshRef.current = requestRefresh;
    const onBlur = () => {
      blurred.current = true;
      setFocusRequired(true);
      genRef.current += 1;
      abortInflight();
      setResult(undefined);
    };
    const onFocus = () => {
      if (document.hidden) return;
      blurred.current = false;
      requestRefresh();
    };
    // 触屏浏览器恢复可见后可能不再派发 window.focus。
    const onFocusIn = () => {
      if (blurred.current && document.hasFocus()) requestRefresh();
    };
    const onVisibility = () => {
      if (document.hidden) onBlur();
      else requestRefresh();
    };
    const onOnline = () => {
      if (!blurred.current) requestRefresh();
    };
    document.addEventListener("focusin", onFocusIn);
    window.addEventListener("blur", onBlur);
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onVisibility);
    window.addEventListener("online", onOnline);
    return () => {
      document.removeEventListener("focusin", onFocusIn);
      window.removeEventListener("blur", onBlur);
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener("online", onOnline);
    };
  }, []);

  useLayoutEffect(() => {
    const automatic = periodic.current;
    periodic.current = false;
    const decl = declarationRef.current;
    const explanations = [readStatus, decl?.operationStatus];
    const disabled =
      decl?.sendState === "unpaired" ||
      decl?.sendState === "takeover_disabled" ||
      explanations.some((status) =>
        operationKeys.some((key) => status?.[key]?.reasonCode === "takeover_disabled")
      );
    const owner = pendingTrace.current ?? trace;
    pendingTrace.current = undefined;
    if (bodyChecked) evaluatedTrace.current = owner;
    const cycle = bodyChecked ? owner?.attempt() : undefined;
    const decision = cycle?.begin("B3.01");
    if (
      !decl ||
      disabled ||
      document.hidden ||
      navigator.onLine === false ||
      epoch !== currentPairingEpoch()
    ) {
      const reason = disabled
        ? "local_only"
        : !decl
          ? "no_declaration"
          : navigator.onLine === false
            ? "offline"
            : epoch !== currentPairingEpoch()
              ? "revoked"
              : "hidden";
      setChecking(false);
      decision?.end("blocked", reason);
      decision?.context().skip("B3.02", reason);
      setResult(undefined);
      return;
    }
    decision?.end("ok", null, "B3.02");
    const { hostId, sessionId, form } = decl;
    const request = new AbortController();
    activeRequestRef.current = request;
    setChecking(true);
    // 失焦时仍可只读核对，但即使请求途中恢复焦点也不能采用这一轮的写票。
    const readOnly = blurred.current;
    const myGen = ++genRef.current;
    const valid = () =>
      !request.signal.aborted &&
      !document.hidden &&
      genRef.current === myGen &&
      epoch === currentPairingEpoch();
    const scheduleRetry = () => {
      clearTimeout(retryTimerRef.current);
      if (document.hidden || navigator.onLine === false || epoch !== currentPairingEpoch()) return;
      retryTimerRef.current = setTimeout(() => {
        if (genRef.current !== myGen) return;
        periodic.current = true;
        setRetryTick((n) => n + 1);
      }, RETRY_INTERVAL_MS);
    };
    const sent = decision?.context().begin("B3.02");
    const promise = fetchAgyView(hostId, sessionId, request.signal, sent?.context());
    sent?.end("ok", null, "B3.03");
    const response = sent?.context().begin("B3.04");
    request.signal.addEventListener("abort", () => response?.drop("response_stale"), {
      once: true,
    });
    const invalidate = () => {
      setChecking(false);
      request.abort();
      if (activeRequestRef.current === request) activeRequestRef.current = null;
      setResult(undefined);
    };
    const fail = (reason: FailureReason = "invalid_response") => {
      if (!valid()) return;
      response?.end("failed", reason);

      if (!automatic) setRefusal(undefined);
      setFailure({ source, reason, renderTrace: response?.context() });
      invalidate();
      scheduleRetry();
    };
    const drainRefresh = () => {
      if (!pendingRefreshRef.current || genRef.current !== myGen) return;
      pendingRefreshRef.current = false;
      if (!document.hidden && navigator.onLine !== false) setRetryTick((n) => n + 1);
    };
    const timeout = setTimeout(() => {
      if (!valid()) return;
      response?.timeout("request_timeout");
      fail("request_timeout");
      // 非协作传输即使 abort 后也可能不结算，不能只等 finally 释放已合并的重查。
      drainRefresh();
    }, 8000);
    const started = Date.now();
    let expiry: ReturnType<typeof setTimeout> | undefined;
    promise
      .then((view) => {
        if (!valid()) return;
        if (view.hostId !== hostId || view.sessionId !== sessionId || view.form !== form)
          return fail();
        if (
          !consistentOperations(view) ||
          view.allowed.some((key) =>
            explanations.some((status) => {
              const read = status?.[key];
              // 需要查原动作和需要取新票都叫 needs_check，只有后者允许继续核验。
              return (
                read &&
                !(
                  read.availability === "needs_check" &&
                  read.reasonCode === "check_required" &&
                  read.recovery === "recheck"
                )
              );
            })
          ) ||
          decl.draftScope !== view.draftScope ||
          (decl.checkScope !== undefined &&
            decl.checkScope !== view.checkScope &&
            (view.binding !== undefined || view.allowed.length > 0)) ||
          !["idle", "busy", "blocked", "unknown"].includes(view.phase) ||
          (view.binding !== undefined && typeof view.binding !== "string") ||
          (view.currentMode !== undefined && typeof view.currentMode !== "string") ||
          (view.modeRevision !== undefined && typeof view.modeRevision !== "string") ||
          (view.modes !== undefined &&
            (!Array.isArray(view.modes) || !view.modes.every((m) => typeof m === "string")))
        )
          return fail();
        if (view.operationStatus !== undefined)
          view.operationStatus = parseOperations(view.operationStatus);
        const p = view.pending;
        if (
          p &&
          (!["questions", "permission", "plan", "preToolReadFile"].includes(p.type) ||
            ![p.turn, p.id, p.revision].every((id) => typeof id === "string" && !!id.trim()) ||
            typeof p.summary !== "string" ||
            p.turn !== view.turn)
        )
          return fail();
        setChecking(false);
        if (readOnly && (view.allowed.length || view.binding)) {
          setRefusal(undefined);
          setFailure(undefined);
          response?.drop("hidden");
          invalidate();
          scheduleRetry();
          return;
        }
        if (view.allowed.length) {
          view.ticketDeadline = started + (view.preToolRemainingMs ?? 90000);
          const remaining = view.ticketDeadline - Date.now();
          if (remaining <= 0) return fail();
          if (p?.type !== "preToolReadFile") expiry = setTimeout(invalidate, remaining);
        }
        if (confirmCheckScope(view.checkScope)) clearPendingDrafts();
        restoreChecks(epoch, view);
        const refusal = sendRefusal(view);
        setRefusal({ source, reason: refusal });
        setFailure(undefined);
        response?.end(
          refusal ? "blocked" : "ok",
          refusal ? draftTraceReason(refusal) : null,
          "B3.05"
        );
        setResult({
          source,
          view,
          renderTrace: response?.context(),
        });
        scheduleRetry();
      })
      .catch((error) => {
        if (valid()) {
          if (revoked(error)) {
            response?.end("failed", "revoked");
            invalidate();
            expireRef.current();
          } else if (targetHidden(error)) {
            response?.end("failed", "target_hidden");
            invalidate();
            // 隐藏卡仅是目标级拒绝：只清当前目标内容，不清其他会话草稿与标记。
            expireRef.current(false, true);
          } else {
            fail(
              error instanceof ApiError && error.status === 503 ? "unavailable" : "request_failed"
            );
          }
        }
      })
      .finally(() => {
        clearTimeout(timeout);
        if (activeRequestRef.current === request) activeRequestRef.current = null;
        drainRefresh();
      });
    return () => {
      request.abort();
      pendingRefreshRef.current = false;
      if (activeRequestRef.current === request) activeRequestRef.current = null;
      clearTimeout(expiry);
      clearTimeout(timeout);
      clearTimeout(retryTimerRef.current);
    };
    // 普通正文刷新产生的新对象不重跑/中止同一目标的资格核验；只按稳定目标键与显式重试调度。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [declarationKey, source, epoch, retryTick, bodyChecked]);

  // 执行前等待有自己的绝对截止时间。重查只替换请求，不能延长仍在展示的旧票。
  useLayoutEffect(() => {
    if (!result || result.source !== source) return;
    const { view } = result;
    if (view.pending?.type !== "preToolReadFile" || view.ticketDeadline === undefined) return;
    const expireTicket = () => {
      setResult((current) => {
        if (current !== result) return current;
        // 只留下历史动作核对所需的只读范围，不打断在途 GET，也不清理其它对象。
        return {
          ...current,
          view: {
            hostId: view.hostId,
            sessionId: view.sessionId,
            form: view.form,
            checkScope: view.checkScope,
            draftScope: view.draftScope,
            viewId: view.viewId,
            allowed: [],
            phase: "unknown",
            reason: "antigravity_read_only",
          },
        };
      });
    };
    const remaining = view.ticketDeadline - Date.now();
    if (remaining <= 0) return expireTicket();
    const timer = setTimeout(expireTicket, remaining);
    return () => clearTimeout(timer);
  }, [result, source]);

  // 相同声明的显式正文刷新不触发重取或撤票，单独说明新号为何没有 /view。
  useLayoutEffect(() => {
    if (
      !trace ||
      !bodyChecked ||
      evaluatedTrace.current === trace ||
      pendingTrace.current === trace
    )
      return;
    evaluatedTrace.current = trace;
    const reason = declarationKey ? "declaration_unchanged" : "no_declaration";
    const decision = trace.attempt().begin("B3.01");
    decision.end(declarationKey ? "ok" : "blocked", reason);
    decision.context().skip("B3.02", reason);
  }, [trace, bodyChecked, declarationKey]);

  const display =
    declaration && result?.source === source && epoch === currentPairingEpoch()
      ? result.view
      : undefined;
  const currentFailure = failure?.source === source ? failure : undefined;
  return {
    display,
    refusalReason: refusal?.source === source ? refusal.reason : undefined,
    // R5：同目标正文刷新不撤票；控制资格只在目标代际/签名变化或新视图结果到达时更新。
    control: display,
    renderTrace: display ? result?.renderTrace : currentFailure?.renderTrace,
    checking,
    focusRequired,
    failed: !!currentFailure,
    failureReason: currentFailure?.reason,
  };
}
