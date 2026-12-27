// 诊断只存在当前配对周期的内存中。上下文只持随机别名，绝不从业务标识派生。
import { createContext } from "react";
import { currentPairingEpoch, subscribePairingEpoch } from "../pairing-epoch";

const nodePattern =
  /^(?:A[124]\.0[1-4]|A3\.0[1-5]|B1\.0[1-3]|B2\.0[12]|B3\.0[1-5]|C1\.0[1-4]|C2\.0[1-5]|D1\.0[1-4]|D[23]\.0[1-3]|S1\.0[1-4])$/;
// 与 Rust safe_reason 的白名单逐项对照，浏览器契约测试检查双向差异。
const reasons = new Set([
  "config_absent",
  "install_unknown",
  "helper_missing",
  "frame_invalid",
  "scan_incomplete",
  "birth_changed",
  "root_changed",
  "multiple_owners",
  "probe_timeout",
  "image_unverified",
  "service_changed",
  "peer_unverified",
  "window_not_connected",
  "launch_unverified",
  "magpie_standalone",
  "contract_unknown",
  "contract_incompatible",
  "record_untrusted",
  "partial_tail",
  "envelope_ambiguous",
  "file_denied",
  "revoked",
  "target_hidden",
  "response_stale",
  "link_empty",
  "link_invalid",
  "no_declaration",
  "turn_unknown",
  "request_timeout",
  "device_unauthorized",
  "draft_only",
  "local_only",
  "request_lost",
  "ticket_stale",
  "device_revoked",
  "ledger_unavailable",
  "worker_failed",
  "reply_lost",
  "target_changed",
  "spawn_uncertain",
  "no_match",
  "ambiguous",
  "not_registered",
  "confirmed",
  "waiting_response",
  "render_stale",
  "permit_busy",
  "exit_pending",
  "owner_lost",
  "reclaimed",
  "config_error",
  "lock_wait",
  "lock_timeout",
  "late_result",
  "invalid_request",
  "request_rejected",
  "unavailable",
  "cancelled",
  "no_observation",
  "offline",
  "hidden",
  "invalid_response",
  "request_failed",
  "refresh_coalesced",
  "declaration_unchanged",
  "takeover_disabled",
  "config_incomplete",
  "config_stale",
  "config_root_unverified",
  "service_not_started",
  "service_starting",
  "service_unreachable",
  "service_unverified",
  "auth_timeout",
  "auth_rejected",
  "window_unverified",
  "send_channel_missing",
  "action_pending",
  "window_busy",
  "decision_pending",
  "provider_missing",
  "object_unverified",
  "check_required",
  "listener_missing",
  "listener_version_mismatch",
  "statusline_missing",
  "statusline_custom",
  "shared_unset",
  "body_only",
]);
type Outcome = "ok" | "blocked" | "unknown" | "failed";
type EventKind = "begin" | "end" | "skip" | "drop" | "timeout";
type TraceEventV1 = {
  v: 1;
  traceId: string;
  spanId: string;
  parentSpanId: string | null;
  node: string;
  side: "browser";
  event: EventKind;
  outcome: Outcome | null;
  reason: string | null;
  next: string | null;
  elapsedMs: number;
  seq: number;
  attempt: number;
  targetRef: string;
  actionRef: string | null;
  generationRef: string | null;
};
function randomId() {
  try {
    const bytes = crypto.getRandomValues(new Uint8Array(16));
    return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
  } catch {
    // 隐私环境禁用随机源时只关诊断，不能影响取票或提交。
    return "";
  }
}
const opaque = (id: string | null) =>
  typeof id === "string" && /^[a-f0-9]{32}$/.test(id) ? id : null;
const safeReason = (reason: string | null) => (reason && reasons.has(reason) ? reason : null);

// 保留本次实际显示的拒因。UI 字典比诊断字典更宽，未知项仅记本地草稿。
export function draftTraceReason(reason?: string) {
  if (reason === "dev_test_required") return "device_unauthorized";
  return safeReason(reason ?? null) ?? "draft_only";
}

// 复制时重新挑选字段和复核字典，不展开外部对象，也不保留未知属性。
function project(e: TraceEventV1): TraceEventV1 | undefined {
  if (
    !opaque(e.traceId) ||
    !opaque(e.spanId) ||
    !opaque(e.targetRef) ||
    typeof e.node !== "string" ||
    !nodePattern.test(e.node) ||
    !["begin", "end", "skip", "drop", "timeout"].includes(e.event) ||
    (e.outcome !== null && !["ok", "blocked", "unknown", "failed"].includes(e.outcome)) ||
    ![e.seq, e.elapsedMs, e.attempt].every((n) => Number.isSafeInteger(n) && n >= 0)
  )
    return;
  return {
    v: 1,
    traceId: e.traceId,
    spanId: e.spanId,
    parentSpanId: opaque(e.parentSpanId),
    node: e.node,
    side: "browser",
    event: e.event,
    outcome: e.outcome,
    reason: safeReason(e.reason),
    next: typeof e.next === "string" && nodePattern.test(e.next) ? e.next : null,
    elapsedMs: e.elapsedMs,
    seq: e.seq,
    attempt: e.attempt,
    targetRef: e.targetRef,
    actionRef: opaque(e.actionRef),
    generationRef: opaque(e.generationRef),
  };
}

let sequence = 0;
const events: TraceEventV1[] = [];
// 仅标记仍在环内的请求。取消本身不能证明网络已返回。
type ReplyLink = "matched" | "unlinked";
const received = new WeakMap<TraceEventV1, ReplyLink>();
const listeners = new Set<() => void>();
export const traceVersion = () => sequence;
export function subscribeTrace(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
function notifyTrace() {
  for (const listener of [...listeners]) {
    try {
      listener();
    } catch {
      // 订阅方各自隔离，不能阻塞业务回执或后续配对清理。
    }
  }
}
function now() {
  try {
    return performance.now();
  } catch {
    // 时钟不可读时投影会拒绝本次事件。
    return Number.NaN;
  }
}
subscribePairingEpoch(() => {
  events.length = 0;
  sequence++;
  notifyTrace();
});

export function createTrace() {
  const epoch = currentPairingEpoch();
  const id = randomId();
  const target = randomId();
  let attempt = 0;
  function context(parent: string | null, action: string | null, count: number): AgyTrace {
    function open(node: string, skip?: string) {
      const spanId = randomId();
      const start = now();
      let closed = false;
      function write(
        event: EventKind,
        outcome: Outcome | null,
        reason: string | null,
        next: string | null = null
      ) {
        if (closed || epoch !== currentPairingEpoch()) return;
        closed = event !== "begin";
        try {
          const entry = project({
            v: 1,
            traceId: id,
            spanId,
            parentSpanId: parent,
            node,
            side: "browser",
            event,
            outcome,
            reason,
            next,
            elapsedMs: Math.max(0, Math.round(now() - start)),
            seq: ++sequence,
            attempt: count,
            targetRef: target,
            actionRef: action,
            generationRef: null,
          });
          if (!entry) return;
          events.push(entry);
          if (events.length > 200) events.shift();
          notifyTrace();
        } catch {
          // 记录与投影失败只丢本条，不能阻止发请求或影响回执结算。
        }
      }
      if (skip !== undefined) write("skip", "blocked", skip);
      else write("begin", null, null);
      return {
        context: () => context(spanId, action, count),
        end: (outcome: Outcome = "ok", reason: string | null = null, next: string | null = null) =>
          write("end", outcome, reason, next),
        timeout: (reason: string) => write("timeout", "unknown", reason),
        drop: (reason: string) => write("drop", "unknown", reason),
      };
    }
    return {
      id,
      headers(): Record<string, string> {
        if (!id || epoch !== currentPairingEpoch()) return {};
        return {
          "X-Tuvis-Trace": id,
          "X-Tuvis-Trace-Attempt": String(count),
          ...(target ? { "X-Tuvis-Trace-Target": target } : {}),
          ...(parent ? { "X-Tuvis-Trace-Span": parent } : {}),
          ...(action ? { "X-Tuvis-Trace-Action": action } : {}),
        };
      },
      responseSeen(matched) {
        if (!parent || epoch !== currentPairingEpoch()) return;
        const sent = events.find(
          (e) => e.traceId === id && e.spanId === parent && e.event === "end"
        );
        if (!sent || received.has(sent)) return;
        received.set(sent, matched ? "matched" : "unlinked");
        sequence++;
        notifyTrace();
      },
      begin: (node) => open(node),
      skip: (node, reason) => {
        open(node, reason);
      },
      attempt: () => context(parent, action, attempt++),
      action: () => context(parent, randomId(), count),
    };
  }
  return context(null, null, 0);
}
export type AgyTrace = {
  id: string;
  headers: () => Record<string, string>;
  responseSeen: (matched: boolean) => void;
  begin: (node: string) => {
    context: () => AgyTrace;
    end: (outcome?: Outcome, reason?: string | null, next?: string | null) => void;
    timeout: (reason: string) => void;
    drop: (reason: string) => void;
  };
  skip: (node: string, reason: string) => void;
  attempt: () => AgyTrace;
  action: () => AgyTrace;
};
export const AgyTraceContext = createContext<AgyTrace | null>(null);

type Branch = {
  node: string;
  begin: number | null;
  exit: number | null;
  children: Branch[];
};

function buildTree(safe: TraceEventV1[]) {
  const spans = new Map<string, Branch>();
  const roots: Branch[] = [];
  for (const e of safe) {
    let branch = spans.get(e.spanId);
    if (!branch) {
      branch = { node: e.node, begin: null, exit: null, children: [] };
      spans.set(e.spanId, branch);
      const parent = e.parentSpanId && spans.get(e.parentSpanId);
      (parent ? parent.children : roots).push(branch);
    }
    if (e.event === "begin") branch.begin = e.seq;
    else branch.exit = e.seq;
  }
  return roots;
}

type QueryStatus =
  | "not_requested"
  | "no_receipt"
  | "blocked"
  | "discarded"
  | "open"
  | "cancelled"
  | "failed"
  | "returned"
  | "gap";

// 只沿父调用关系归因。环形淘汰、缺出口或尚未返回均不能借用别轮结果。
function describeQuery(root: TraceEventV1, safe: TraceEventV1[], replies: Map<number, ReplyLink>) {
  const child = (e: TraceEventV1, node: string) =>
    safe.find((v) => v.parentSpanId === e.spanId && v.node === node);
  const exit = (e: TraceEventV1) => safe.find((v) => v.spanId === e.spanId && v.event !== "begin");
  let link: ReplyLink | null = null;
  const result = (status: QueryStatus, node: string, reason: string | null = null) => ({
    traceId: root.traceId,
    attempt: root.attempt,
    spanId: root.spanId,
    link,
    status,
    node,
    reason,
  });
  if (!exit(root)) return result("open", root.node);
  const sent = child(root, "B3.02");
  if (!sent) return result("gap", "B3.02");
  const dispatched = exit(sent);
  if (!dispatched) return result("open", sent.node);
  if (dispatched.event === "skip") return result("not_requested", sent.node, dispatched.reason);
  if (dispatched.outcome !== "ok") return result("failed", sent.node, dispatched.reason);
  link = replies.get(dispatched.seq) ?? null;
  const response = child(sent, "B3.04");
  if (!response) return result("gap", "B3.04");
  const reply = exit(response);
  if (!reply) return result("open", response.node);
  const seen = replies.has(dispatched.seq);
  if (reply.event === "drop" || (seen && reply.event === "timeout"))
    return result(seen ? "discarded" : "cancelled", reply.node, reply.reason);
  if (!seen && (reply.event === "timeout" || reply.reason === "request_failed"))
    return result("no_receipt", "B3.03", reply.reason);
  if (reply.outcome !== "ok")
    return result(reply.outcome === "blocked" ? "blocked" : "failed", reply.node, reply.reason);
  const render = child(response, "B3.05");
  if (!render) return result("gap", "B3.05");
  if (!exit(render)) return result("open", render.node);
  return link === "matched" ? result("returned", reply.node) : result("gap", "B3.03");
}

export function traceReport(trace: AgyTrace) {
  try {
    const replies = new Map<number, ReplyLink>();
    const safe: TraceEventV1[] = [];
    for (const event of events) {
      const e = project(event);
      if (!e) continue;
      safe.push(e);
      const link = received.get(event);
      if (link) replies.set(e.seq, link);
    }
    const queries = safe
      .filter((e) => e.node === "B3.01" && e.event === "begin")
      .map((e) => describeQuery(e, safe, replies));
    let current: ReturnType<typeof describeQuery> | null = null;
    for (const q of queries) {
      if (q.traceId === trace.id && (!current || q.attempt >= current.attempt)) current = q;
    }
    // 选卡和动作可以共用诊断号，只有本轮查询参与控制断点判定。
    const own = safe.filter(
      (e) =>
        e.traceId === trace.id &&
        (!current || (e.node.startsWith("B3.") && e.attempt === current.attempt))
    );
    const report = {
      shortId: opaque(trace.id)?.slice(0, 8) ?? "",
      lastSuccess:
        own
          .slice()
          .reverse()
          .find((e) => e.outcome === "ok")?.node ?? null,
      firstFailure: own.find((e) => e.outcome && e.outcome !== "ok")?.node ?? null,
      current,
      queries,
      tree: buildTree(safe),
      events: safe,
    };
    return { shortId: report.shortId, current, text: JSON.stringify(report) };
  } catch {
    return {
      shortId: "",
      current: null,
      text: '{"shortId":"","lastSuccess":null,"firstFailure":null,"current":null,"queries":[],"tree":[],"events":[]}',
    };
  }
}
export function traceSummary(trace: AgyTrace) {
  return traceReport(trace).text;
}
