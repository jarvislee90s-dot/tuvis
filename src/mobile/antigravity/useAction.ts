import { ApiError } from "../api";
import { AgyTraceContext, createTrace, type AgyTrace } from "./trace";
import { useContext, useLayoutEffect, useRef, useState, useSyncExternalStore } from "react";
import { currentPairingEpoch, subscribePairingEpoch } from "../pairing-epoch";
import {
  actionSizeError,
  confirmAgyObserved,
  getAgyReceipt,
  ownsReceipt,
  revoked,
  targetHidden,
  sendAgy,
  type ActionRequest,
  type Receipt,
} from "./api";
import { newActionId } from "../codexIpcApi";

import {
  subscribeMarkers,
  readTracking,
  updateTracking,
  actionTracking,
  prefix,
  remember,
  recall,
  clearAgyMarkers,
} from "./markers";
let watching = false;
function watchPairing() {
  if (watching) return;
  watching = true;
  subscribePairingEpoch(clearAgyMarkers);
}

const AUTO_BACKOFF_MS = [1000, 2000, 3000, 5000, 8000, 10000];

// 多个恢复入口可以同时挂载。只合并同一配对、目标和原动作的读取，最后一位离开才中止。
type Read = { controller: AbortController; result: Promise<Receipt>; users: number };
const reads = new Map<string, Read>();
function readOnce(host: string, sid: string, id: string, signal: AbortSignal, trace: AgyTrace) {
  const key = JSON.stringify([currentPairingEpoch(), host, sid, id]);
  let entry = reads.get(key);
  if (!entry) {
    const controller = new AbortController();
    const result = getAgyReceipt(host, sid, id, controller.signal, trace);
    entry = { controller, result, users: 0 };
    reads.set(key, entry);
    const clear = () => {
      if (reads.get(key) === entry) reads.delete(key);
    };
    void result.then(clear, clear);
  }
  const read = entry;
  read.users++;
  const leave = () => {
    if (--read.users === 0 && reads.get(key) === read) {
      reads.delete(key);
      read.controller.abort();
    }
  };
  signal.addEventListener("abort", leave, { once: true });
  return read.result;
}

function deadline(controller: AbortController, onTimeout: () => void) {
  const timer = setTimeout(onTimeout, 15000);
  controller.signal.addEventListener("abort", () => clearTimeout(timer), { once: true });
  return timer;
}

type Props = {
  form?: "cli" | "app";
  viewId: string;
  queueOnly: boolean;
  objectIds: string[];
  host: string;
  sid: string;
  epoch: number;
  active: boolean;
  expire: (retry?: boolean, structured?: boolean) => void;
  refresh: () => void;
  onObserved?: () => void;
  confirmed: (id: string) => void;
  submitted: (id: string) => void;
  invalid: (id: string, index: number) => void;
};
// 调用方按原目标和配对代际挂载。每次确认只产生一个动作，后续只允许查原动作。
export function useAction({
  form = "cli",
  viewId,
  queueOnly,
  objectIds,
  host,
  sid,
  epoch,
  active,
  expire,
  refresh,
  onObserved,
  confirmed,
  submitted,
  invalid,
}: Props) {
  const selectedTrace = useContext(AgyTraceContext);
  // 仅当前组件内部关联待核对的原动作。真实键不传入记录器，也不参与诊断号生成。
  const pendingTrace = useRef<{ id: string; trace: AgyTrace } | undefined>(undefined);
  function actionTrace(id: string) {
    if (pendingTrace.current?.id !== id) {
      pendingTrace.current = { id, trace: (selectedTrace ?? createTrace()).action() };
    }
    return pendingTrace.current.trace;
  }
  const key = prefix + JSON.stringify([host, sid, form, "send", viewId]);
  const legacy = form === "cli" ? prefix + JSON.stringify([host, sid, "cli", "send"]) : undefined;
  const pendingKey = () => (recall(key) ? key : (legacy ?? key));
  const [terminal, setTerminal] = useState<Receipt["state"]>();
  const snapshot = useSyncExternalStore(subscribeMarkers, () => readTracking(pendingKey()));
  const tracked = typeof snapshot === "object" ? snapshot : undefined;
  const displayedId = typeof snapshot === "string" ? snapshot : tracked?.id;
  const state = displayedId ? (tracked?.state ?? "unknown") : terminal;
  const notFound = !!tracked?.notFound;
  const confirmationBlocked = !tracked?.registered || notFound;
  const ledgerMissing = notFound && !!tracked?.registered;
  useLayoutEffect(() => {
    if (state !== "queued") return;
    const timer = setTimeout(() => {
      // 原动作标记仍在时保留核对入口（即便展示态为 queued 到期也不失去核对按钮）。
      if (!recall(pendingKey())) setTerminal(undefined);
    }, 2500);
    return () => clearTimeout(timer);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [state, key]);
  const [loading, setLoading] = useState(false);
  const lock = useRef<AbortController | null>(null);
  const pollKeyRef = useRef("");
  const pendingRecoveryRef = useRef(false);
  const writing = useRef(false);
  const pollTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const backoffIdxRef = useRef(0);

  const activeRef = useRef(active);
  activeRef.current = active;
  function uncertain(source: string, id: string, missing = false) {
    const previous = actionTracking(source, id);
    updateTracking(source, id, {
      state: previous.observed && !previous.conflict ? "observed" : "unknown",
      notFound: missing || previous.notFound,
    });
  }
  // 只消费通过 ownsReceipt 的原动作。新冲突保留曾观察到的历史，但撤下原确认入口。
  function recordReceipt(source: string, receipt: Receipt) {
    const previous = actionTracking(source, receipt.actionId);
    if (recall(source) !== receipt.actionId) return false;
    if (previous.conflict && (receipt.state === "observed" || receipt.state === "applied"))
      return false;
    const conflict =
      previous.conflict ||
      (receipt.state === "unknown" && receipt.reasonCode === "evidence_conflict");
    const observed = previous.observed || receipt.state === "observed";
    const pending = ["checking", "accepted", "unknown", "observed"].includes(receipt.state);
    updateTracking(source, receipt.actionId, {
      registered: true,
      observed,
      conflict,
      notFound: false,
      checkingConfirmation: false,
      state: pending && conflict ? "unknown" : pending && observed ? "observed" : receipt.state,
    });
    return true;
  }
  const mounted = useRef(false);
  const current = () =>
    mounted.current && epoch === currentPairingEpoch() && navigator.onLine && !document.hidden;
  // 普通未发只解除原标记并保留编辑内容，不在补查时自动发送。
  function releaseUnsent(source: string, receipt: Receipt) {
    if (recall(source) !== receipt.actionId) return;
    if (typeof receipt.invalidAttachment === "number")
      invalid(receipt.actionId, receipt.invalidAttachment);
    setTerminal("notSent");
    remember(source);
  }
  // GET 与 /confirm 共用的人工确认核销：仅在带人工核对标志的 observed/unknown 回执、
  // 且原标记槽位当前仍保存同一 actionId（未被新动作替换）时结算，按原 source 清除。
  function settleManualReceipt(receipt: Receipt, actionId: string, source: string = pendingKey()) {
    if (recall(source) !== actionId) return false;
    if (
      (receipt.state === "observed" && receipt.manualConfirmed === true) ||
      (receipt.state === "unknown" && receipt.manualNotObserved === true)
    ) {
      remember(source);
      clearTimeout(pollTimerRef.current);
      confirmed(actionId);
      setTerminal(undefined);
      refresh();
      return true;
    }
    return false;
  }
  // 超时与正常返回共用收尾。中止后即使传输层迟迟不返回，也不占住下一次只读核对。
  function finish(controller: AbortController, source: string, actionId: string) {
    if (lock.current !== controller) return;
    lock.current = null;
    setLoading(false);
    const recover = pendingRecoveryRef.current;
    pendingRecoveryRef.current = false;
    if (recall(source) !== actionId) return;
    if (recover) void execute();
    else maybeSchedule(source, actionId);
  }

  async function execute(req?: ActionRequest) {
    const clicked = req ? (selectedTrace ?? createTrace()).action().begin("C1.01") : undefined;
    const skip = () => {
      clicked?.end("blocked", "local_only");
      clicked?.context().skip("C1.02", "local_only");
    };
    if (!current() || !activeRef.current || lock.current) return skip();
    if (req && actionSizeError(req)) return skip();
    const source = req ? key : pendingKey();
    const saved = recall(pendingKey());
    if (req && saved) return skip();
    const actionId = req?.actionId ?? saved;
    if (!actionId) return skip();
    clicked?.end("ok", null, "C1.02");
    if (clicked) pendingTrace.current = { id: actionId, trace: clicked.context() };
    const trace = actionTrace(actionId);
    const controller = new AbortController();
    clearTimeout(pollTimerRef.current);
    lock.current = controller;
    writing.current = !!req;
    setTerminal(undefined);
    setLoading(true);
    if (req) {
      remember(key, actionId);
      updateTracking(key, actionId, { state: "checking" });
      submitted(actionId);
    }
    const valid = () =>
      lock.current === controller &&
      !controller.signal.aborted &&
      current() &&
      recall(source) === actionId;
    const sent = req ? trace.begin("C1.02") : undefined;
    const reply = req ? sent!.context().begin("C2.03") : trace.attempt().begin("D1.03");
    controller.signal.addEventListener("abort", () => reply.drop("response_stale"), { once: true });
    const timer = deadline(controller, () => {
      if (lock.current === controller) {
        reply.timeout("request_timeout");
        controller.abort();
        if (recall(source) === actionId) uncertain(source, actionId);
        finish(controller, source, actionId);
      }
    });
    try {
      const request = req ? sendAgy(req, controller.signal, sent!.context()) : undefined;
      sent?.end("ok", null, "C1.03");
      const receipt = req
        ? await request!.catch((error: unknown) => {
            if (
              !valid() ||
              req.kind !== "send" ||
              !req.objectIds.length ||
              targetHidden(error) ||
              !(error instanceof ApiError) ||
              (error.status !== 409 && (error.status !== 403 || revoked(error)))
            )
              throw error;
            // HTTP 拒绝本身不证明未发。只读查询原动作，确认后才标注需要重选的对象。
            return readOnce(host, sid, actionId, controller.signal, reply.context());
          })
        : await readOnce(host, sid, actionId, controller.signal, reply.context());
      if (!valid()) return reply.drop("response_stale");
      if (
        !ownsReceipt(
          { expectedHostId: host, sessionId: sid, actionId },
          receipt,
          epoch,
          currentPairingEpoch()
        )
      ) {
        reply.drop("target_changed");
        uncertain(source, actionId);
        return;
      }
      reply.end("ok");
      // 旧版动作不带物理身份。仅按原 ID 查结论，不将旧确认、重试或核销移交当前视图。
      if (legacy && source === legacy) {
        if (["applied", "queued", "notSent", "takenBack", "retracted"].includes(receipt.state)) {
          remember(legacy);
          setTerminal(undefined);
        } else uncertain(source, actionId);
        return;
      }
      const firstObservation =
        receipt.state === "observed" && !actionTracking(source, actionId).observed;
      if (!recordReceipt(source, receipt)) return;
      if (settleManualReceipt(receipt, actionId, source)) return;
      // 仅首次观察时通知详情补读。沿用原标记的观察历史，切卡恢复、重复回执均不重触发。
      if (firstObservation) onObserved?.();
      if (receipt.state === "notSent" && !receipt.manualNotObserved)
        return releaseUnsent(source, receipt);
      // 兼容历史人工核销墓碑。普通 observed 不作唯一送达结论。
      if (["applied", "queued", "notSent", "takenBack", "retracted"].includes(receipt.state)) {
        setTerminal(receipt.state === "notSent" ? undefined : receipt.state);
        remember(source);
        confirmed(actionId);
        refresh();
      }
    } catch (error) {
      if (!valid()) return reply.drop("response_stale");
      reply.end(
        "unknown",
        error instanceof ApiError && error.status === 404
          ? actionTracking(source, actionId).registered
            ? "ledger_unavailable"
            : "not_registered"
          : "request_lost"
      );
      if (error instanceof ApiError && error.status === 404) {
        // 未查到登记不是「确认未发送」：不清标记、不清草稿、不放行重发，禁止再点确认。
        uncertain(source, actionId, true);
        return;
      }
      // 瞬时读失败（503/网络）不解除 404 只读限制；仅有效回执、目标切换或标记变化才解除。
      // 已展示 observed 后，网络错误不得把它降级覆盖。
      uncertain(source, actionId);
      if (revoked(error)) {
        remember(key);
        expire();
      } else if (targetHidden(error)) expire(false, true);
      else if (req) refresh();
    } finally {
      clearTimeout(timer);
      finish(controller, source, actionId);
    }
  }
  function maybeSchedule(source: string, actionId: string | undefined) {
    if (!actionId || source !== key || form !== "cli") return;
    // 同一时刻只允许一个在途回执请求；调度由该请求结束时统一负责。
    if (lock.current) return;
    if (recall(pendingKey()) !== actionId) return;
    if (!current() || !activeRef.current) return;
    const tracking = actionTracking(source, actionId);
    const st = tracking.state;
    if (
      (st === "observed" && !tracking.notFound && !tracking.checkingConfirmation) ||
      st === "applied" ||
      st === "queued" ||
      st === "notSent" ||
      st === "takenBack" ||
      st === "retracted"
    )
      return;
    const pollKey = `${source}|${actionId}`;
    if (pollKeyRef.current !== pollKey) {
      pollKeyRef.current = pollKey;
      backoffIdxRef.current = 0;
    }
    const elapsed = Date.now() - tracking.started;
    const delay =
      tracking.notFound || elapsed > 120000
        ? 15000
        : AUTO_BACKOFF_MS[Math.min(backoffIdxRef.current, AUTO_BACKOFF_MS.length - 1)];
    backoffIdxRef.current += 1;
    clearTimeout(pollTimerRef.current);
    pollTimerRef.current = setTimeout(() => {
      // 定时器触发时复核原动作/原目标/原调度键，避免已被替换的动作被迟到定时器查询。
      if (pollKeyRef.current !== pollKey) return;
      if (recall(pendingKey()) !== actionId) return;
      if (!current() || !activeRef.current || lock.current) return;
      void execute();
    }, delay);
  }

  function immediateCheck() {
    if (!current() || !activeRef.current) return;
    if (!recall(pendingKey())) return;
    if (lock.current) {
      // 在途 GET 已覆盖恢复事件。写请求结束后再按原 ID 读一次。
      if (writing.current) pendingRecoveryRef.current = true;
      backoffIdxRef.current = 0;
      return;
    }
    clearTimeout(pollTimerRef.current);
    backoffIdxRef.current = 0;
    void execute();
  }
  const immediateRef = useRef(immediateCheck);
  immediateRef.current = immediateCheck;

  useLayoutEffect(() => {
    const onVisibility = () => {
      if (document.hidden) {
        clearTimeout(pollTimerRef.current);
        lock.current?.abort();
        lock.current = null;
        pendingRecoveryRef.current = false;
        setLoading(false);
      } else {
        immediateRef.current();
      }
    };
    const onOnline = () => immediateRef.current();
    document.addEventListener("visibilitychange", onVisibility);
    window.addEventListener("online", onOnline);
    if (form === "cli") window.addEventListener("focus", onOnline);
    return () => {
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener("online", onOnline);
      window.removeEventListener("focus", onOnline);
    };
  }, [form]);

  useLayoutEffect(() => {
    watchPairing();
    mounted.current = true;
    return () => {
      mounted.current = false;
      clearTimeout(pollTimerRef.current);
      lock.current?.abort();
      lock.current = null;
    };
  }, []);
  // 同槽换成仅有查询标记的新动作，立即丢弃旧请求，先按新 ID 取证。
  // 本页刚刚提交的动作已有 checking 快照，不在 POST 尚未结束时抢读。
  const previousId = useRef(displayedId);
  useLayoutEffect(() => {
    const changed = previousId.current !== displayedId;
    previousId.current = displayedId;
    if (!changed || !active || !displayedId || typeof snapshot !== "string") return;
    lock.current?.abort();
    lock.current = null;
    pendingRecoveryRef.current = false;
    clearTimeout(pollTimerRef.current);
    immediateRef.current();
  }, [active, displayedId, snapshot]);
  useLayoutEffect(() => {
    if (!active) {
      lock.current?.abort();
      lock.current = null;
      clearTimeout(pollTimerRef.current);
      pendingRecoveryRef.current = false;
      pollKeyRef.current = "";
      setLoading(false);
      return;
    }
    const source = pendingKey();
    const saved = recall(source);
    if (saved) {
      actionTracking(source, saved);
      void execute();
    }
    // 只在重新取得可信声明时恢复一次，普通刷新不轮询回执。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [active, key]);
  function message(binding: string, text: string, actionId: string): ActionRequest {
    return {
      expectedHostId: host,
      sessionId: sid,
      binding,
      actionId,
      kind: "send",
      text,
      objectIds,
      ...(queueOnly ? { queueOnly: true } : {}),
    };
  }
  /** R3 Task 14：人工确认已在原会话观察到消息。只记录人工确认并解除本动作等待，
   * 不产生新的 CLI 投递、不重发、不伪造官方回执；随后刷新视图取得下一条独立动作资格。 */
  async function manualConfirm(kind: "observed" | "notObserved" = "observed") {
    if (!current() || !active || lock.current || confirmationBlocked) return;
    const source = pendingKey();
    const actionId = recall(source);
    if (!actionId || actionId !== displayedId) return;
    const shown = actionTracking(source, actionId);
    if (
      !shown.registered ||
      shown.notFound ||
      shown.state !== (kind === "observed" ? "observed" : "unknown")
    )
      return;
    const controller = new AbortController();
    clearTimeout(pollTimerRef.current);
    lock.current = controller;
    writing.current = true;
    setLoading(true);
    updateTracking(source, actionId, { checkingConfirmation: true });
    const timer = deadline(controller, () => {
      controller.abort();
      finish(controller, source, actionId);
    });
    const trace = actionTrace(actionId);
    try {
      const receipt = await confirmAgyObserved(host, sid, actionId, controller.signal, kind, trace);
      if (lock.current !== controller || !current() || controller.signal.aborted) return;
      if (
        !ownsReceipt(
          { expectedHostId: host, sessionId: sid, actionId },
          receipt,
          epoch,
          currentPairingEpoch()
        )
      ) {
        uncertain(source, actionId);
        return;
      }
      // 迟到回包防护：原标记槽位已被新动作替换时不核销、不清稿、不覆盖状态。
      if (recall(source) !== actionId) return;
      if (!recordReceipt(source, receipt)) return;
      if (settleManualReceipt(receipt, actionId, source)) return;
      if (
        kind === "observed" &&
        receipt.manualConfirmed === true &&
        (receipt.state === "observed" || receipt.state === "applied")
      ) {
        // 兼容已返回 applied 的旧服务端人工确认回执（同样先核对当前标记归属）。
        remember(source);
        confirmed(actionId);
        setTerminal(undefined);
        refresh();
      } else if (receipt.state === "notSent" && !receipt.manualNotObserved) {
        releaseUnsent(source, receipt);
      } else if (receipt.state === "notSent" && receipt.manualNotObserved === true) {
        // 兼容历史已写入墓碑行的 200 回执：与确认结算一致清标记清稿并刷新。
        remember(source);
        confirmed(actionId);
        setTerminal(undefined);
        refresh();
      }
    } catch (error) {
      if (lock.current !== controller || !current() || controller.signal.aborted) return;
      if (recall(source) !== actionId) return;
      if (revoked(error)) {
        remember(source);
        expire();
      } else if (targetHidden(error)) {
        expire(false, true);
      } else {
        uncertain(source, actionId);
        // 409/404 时补一次只读回执核对：确认原动作是否已在服务端落人工核对、
        // 返回普通 notSent/observed 的真实阶段，或确实尚未查到登记（404 禁止再点确认）。
        if (
          !controller.signal.aborted &&
          error instanceof ApiError &&
          (error.status === 409 || error.status === 404)
        ) {
          uncertain(source, actionId, true);
          try {
            const latest = await readOnce(host, sid, actionId, controller.signal, trace);
            if (
              lock.current !== controller ||
              !current() ||
              controller.signal.aborted ||
              recall(source) !== actionId
            )
              return;
            if (
              ownsReceipt(
                { expectedHostId: host, sessionId: sid, actionId },
                latest,
                epoch,
                currentPairingEpoch()
              )
            ) {
              if (!recordReceipt(source, latest)) return;
              if (settleManualReceipt(latest, actionId, source)) return;
              if (latest.state === "notSent") releaseUnsent(source, latest);
            }
          } catch (readError) {
            if (lock.current !== controller || !current() || recall(source) !== actionId) return;
            if (revoked(readError)) expire();
            else if (targetHidden(readError)) expire(false, true);
            else if (readError instanceof ApiError && readError.status === 404) {
              uncertain(source, actionId, true);
            }
          }
        }
      }
    } finally {
      clearTimeout(timer);
      finish(controller, source, actionId);
    }
  }
  return {
    state,
    notFound,
    displayedId,
    ledgerMissing,
    confirmationBlocked,
    loading,
    manualConfirm,
    hasPendingSend: () => !!recall(pendingKey()),
    // 预检用与 newActionId 同长的 UUID，不在编辑时分配真实动作。
    sizeError: (binding: string, text: string) =>
      actionSizeError(message(binding, text, "00000000-0000-4000-8000-000000000000")),
    check: () => execute(),
    submit: (binding: string, text: string) => {
      // 同步在途/已有原动作标记时绝不分配第二个意图 ID，也不发新请求。
      if (!current() || !activeRef.current || lock.current || recall(pendingKey())) {
        return Promise.resolve();
      }
      return execute(message(binding, text, newActionId()));
    },
  };
}
