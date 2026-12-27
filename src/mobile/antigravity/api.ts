import {
  operationKeys,
  parseOperations,
  sendStates,
  validDraftScope,
  type SendState,
  type OperationKey,
  type OperationStatus,
} from "./operationStatus";
export type {
  OperationDecision,
  OperationKey,
  OperationStatus,
  SendState,
} from "./operationStatus";
import { createTrace, type AgyTrace } from "./trace";
import { validQuestions } from "./answers";
import { ApiError } from "../api";

export type Target = { expectedHostId: string; sessionId: string; binding: string };
export type Ticket = Target & { actionId: string };
export type Answer = { questionId: string; values: string[]; freeText?: string; skip?: boolean };
export type Pending = {
  id: string;
  revision: string;
  turn: string;
  type: "preToolReadFile" | "permission" | "questions" | "plan";
  choices: string[];
  summary: string;
  questions: Question[];
  planFullContent?: boolean;
  planText?: string;
};
export type Question = {
  id: string;
  label: string;
  values: string[];
  multiple: boolean;
  required: boolean;
  allowText: boolean;
  allowSkip?: boolean;
};
export type ActionRequest = Ticket &
  (
    | { kind: "send"; text: string; objectIds: string[]; queueOnly?: boolean }
    | { kind: "approve" | "reject"; turn: string; id: string; revision: string }
    | { kind: "answer"; turn: string; id: string; revision: string; answers: Answer[] }
    | { kind: "mode"; revision: string; value: string }
    | {
        kind: "acceptPlan" | "returnPlan";
        turn: string;
        id: string;
        revision: string;
        feedback?: string;
      }
    | { kind: "stop"; turn: string }
    | {
        kind: "steer";
        path: "native" | "afterStop";
        turn: string;
        itemId: string;
        revision: string;
      }
  );
export type Receipt = {
  stopState?: string;
  invalidAttachment?: number;
  hostId: string;
  sessionId: string;
  actionId: string;
  state:
    | "takenBack"
    | "retracted"
    | "notSent"
    | "queued"
    | "checking"
    | "accepted"
    | "applied"
    | "observed"
    | "unknown";
  reason?: string;
  /** 后端白名单拒绝短码（WP3 Task 08）；仅诊断展示，不参与 ownsReceipt 结算。 */
  reasonCode?: string;
  /** 用户已在原会话人工核对确认（R3 Task 14）；不冒充官方回执。 */
  manualConfirmed?: boolean;
  /** 用户已核对原会话未出现该消息（unknown 异常处理）；原动作保持未知且不重发。 */
  manualNotObserved?: boolean;
};
export type QueueEdit = Ticket & { revision: string } & (
    | { kind: "pause" | "resume" }
    | { kind: "retract" | "takeBack" | "recover" | "discard"; itemId: string }
  );
export type DraftFile = {
  objectId: string;
  path: string;
  size: number;
  isImage: boolean;
  valid: boolean;
  expiresAt?: number;
  remainingMs?: number;
};
export type Draft = { text: string; objectIds: string[]; files?: DraftFile[] };
export type QueueRow = {
  itemId: string;
  summary: string;
  editable: boolean;
  recoverable?: boolean;
};
export type OutboxView = {
  hostId: string;
  sessionId: string;
  revision: string;
  paused: boolean;
  items: QueueRow[];
  draft?: Draft;
  viewId?: string;
  canResume?: boolean;
  releaseOnly?: boolean;
  waiting?: boolean;
  reason?: string;
  nextCursor?: string;
  actionId?: string;
  itemId?: string;
  kind?: QueueEdit["kind"];
};
export type ControlView = {
  checkScope?: string;
  viewId?: string;
  hostId: string;
  sessionId: string;
  form: "cli" | "app";
  binding?: string;
  turn?: string;
  phase: "idle" | "busy" | "blocked" | "unknown";
  allowed: OperationKey[];
  operationStatus?: OperationStatus;
  draftScope?: string;
  ticketDeadline?: number;
  steerPath?: "native" | "afterStop";
  currentMode?: string;
  modes?: string[];
  modeRevision?: string;
  pending?: Pending;
  preToolFile?: {
    fileName: string;
    startLine: number | null;
    endLine: number | null;
    byteOffset: string | null;
  };
  preToolRemainingMs?: number;
  preToolReason?: "approval_record_missing" | "approval_test_restart_required";
  outbox?: OutboxView;
  reason?: string;
  /** 发送资格九态（R4 Task 07）：只用于原因展示，不代替 binding/allowed/POST 校验。 */
  sendState?: SendState;
};

// 旧服务使用不透明票，不能由前缀推导授权。只拒绝已知异类票。
// 真实的决定授权可以与 s-/q- 关联，同一响应仍须逐项校验。
function compatibleTicket(v: ControlView) {
  const nonempty = (id: unknown): id is string => typeof id === "string" && !!id.trim();
  if (v.turn !== undefined && !nonempty(v.turn)) return false;
  if (!v.allowed.length) return true;
  if (
    !nonempty(v.binding) ||
    v.binding.length > 256 ||
    !/^[a-zA-Z0-9._:-]+$/.test(v.binding) ||
    (v.viewId !== undefined && !nonempty(v.viewId)) ||
    (v.checkScope !== undefined && !nonempty(v.checkScope))
  )
    return false;
  if (v.form === "app") return !/^[sq]-/.test(v.binding);
  if (v.form !== "cli" || v.binding.startsWith("a-")) return false;
  if (
    v.binding.startsWith("d-") &&
    v.allowed.some((op) => ["send", "queue", "manageQueue", "attach"].includes(op))
  )
    return false;
  if (v.binding.startsWith("s-") && v.allowed.some((op) => op === "queue" || op === "manageQueue"))
    return false;
  return true;
}

// 仅提取已校验视图中的静态拒因。跨自动重查只保留短码，不保留票或可执行对象。
export function sendRefusal(view: ControlView) {
  const code = view.operationStatus?.send?.reasonCode;
  if (code && code !== "ready" && code !== "check_required") return code;
  if (view.sendState === undefined || view.sendState === "window_unverified") {
    switch (view.reason) {
      case "root_changed":
      case "birth_changed":
      case "peer_unverified":
      case "window_not_connected":
      case "launch_unverified":
      case "magpie_standalone":
        return view.reason;
    }
  }
  if (view.sendState && view.sendState !== "ready" && view.sendState !== "unpaired")
    return view.sendState;
  if (view.reason === "dev_test_required" || view.reason === "send_channel_missing")
    return view.reason;
}

// 只解释执行前单次读文件。范围不完整、与普通票混用或回退成旧 permission 卡都不能动。
export function preToolFile(v: ControlView) {
  const p = v.pending;
  const f = v.preToolFile;
  const line = (n: unknown) =>
    n === null || (typeof n === "number" && Number.isInteger(n) && n > 0 && n <= 0xffffffff);
  if (
    p?.type !== "preToolReadFile" ||
    p.summary !== "read_file" ||
    !f ||
    typeof f.fileName !== "string" ||
    f.fileName.length > 128 ||
    !/^[A-Za-z0-9 _-][A-Za-z0-9._ -]*\.(txt|md)$/.test(f.fileName) ||
    !line(f.startLine) ||
    !line(f.endLine) ||
    (f.endLine !== null && f.endLine < (f.startLine ?? 1)) ||
    (f.byteOffset !== null &&
      (typeof f.byteOffset !== "string" ||
        !/^(0|[1-9]\d{0,18})$/.test(f.byteOffset) ||
        (f.byteOffset.length === 19 && f.byteOffset > "9223372036854775807") ||
        f.startLine !== null ||
        f.endLine !== null))
  )
    return;
  return f;
}
function validPreTool(v: ControlView) {
  const p = v.pending;
  if (
    !(typeof v.binding === "string" && v.binding.startsWith("d-pretool-")) &&
    p?.type !== "preToolReadFile" &&
    v.preToolFile === undefined &&
    v.preToolRemainingMs === undefined
  )
    return true;
  return (
    !!preToolFile(v) &&
    typeof v.binding === "string" &&
    v.binding.startsWith("d-pretool-") &&
    !!p &&
    v.form === "cli" &&
    v.phase === "blocked" &&
    v.reason === "decision_pending" &&
    v.sendState === "window_busy" &&
    !v.preToolReason &&
    !!v.operationStatus &&
    validDraftScope(v.checkScope) &&
    typeof v.preToolRemainingMs === "number" &&
    Number.isSafeInteger(v.preToolRemainingMs) &&
    v.preToolRemainingMs > 0 &&
    v.preToolRemainingMs <= 90000 &&
    Array.isArray(p.choices) &&
    v.allowed.length > 0 &&
    new Set(v.allowed).size === v.allowed.length &&
    p.choices.length === v.allowed.length &&
    v.allowed.every((op) => (op === "approve" || op === "reject") && p.choices.includes(op))
  );
}
export function consistentOperations(v: ControlView): boolean {
  if (
    !Array.isArray(v.allowed) ||
    !v.allowed.every((op) => operationKeys.includes(op)) ||
    !compatibleTicket(v) ||
    !validPreTool(v) ||
    (v.draftScope !== undefined && !validDraftScope(v.draftScope))
  )
    return false;
  const send = v.allowed.includes("send");
  // 全局失权不能与任何操作共存。普通发送的独立阻塞不覆盖已核实的决定对象。
  if (
    v.sendState === "unpaired" ||
    (v.allowed.length &&
      (v.sendState === "takeover_disabled" ||
        (v.reason !== undefined &&
          (send ||
            ![
              "busy",
              "window_busy",
              "decision_pending",
              "action_pending",
              "dev_test_required",
              "contract_unknown",
              "contract_incompatible",
              "permit_busy",
            ].includes(v.reason)))))
  )
    return false;
  if (
    v.sendState !== undefined &&
    (!sendStates.includes(v.sendState) || (v.sendState === "ready") !== send)
  )
    return false;
  if (v.operationStatus === undefined) return true;
  const status = parseOperations(v.operationStatus);
  if (
    !status ||
    (v.allowed.length > 0 && status.send?.reasonCode === "takeover_disabled") ||
    v.allowed.some((op) => status[op]?.availability !== "ready") ||
    operationKeys.some((op) => status[op]?.availability === "ready" && !v.allowed.includes(op))
  )
    return false;
  if (
    v.allowed.length &&
    (v.form !== "cli" ||
      ![v.binding, v.viewId, v.turn].every((id) => typeof id === "string" && !!id.trim()))
  )
    return false;
  if (
    send &&
    (v.sendState !== "ready" || v.pending || v.phase !== "idle" || !/^[sq]-/.test(v.binding!))
  )
    return false;
  return true;
}

// 以实际传输的 UTF-8 JSON 字节为准，包含身份字段和转义开销。
export function actionSizeError(
  req: ActionRequest | QueueEdit
): "textTooLarge" | "requestTooLarge" | undefined {
  const encoder = new TextEncoder();
  if (req.kind === "send" && encoder.encode(req.text).byteLength > 32 * 1024) return "textTooLarge";
  if (encoder.encode(JSON.stringify(req)).byteLength > 64 * 1024) return "requestTooLarge";
}

export function ownsReceipt(
  t: Pick<Ticket, "expectedHostId" | "sessionId" | "actionId">,
  r: Receipt,
  before: number,
  now: number
) {
  return (
    before === now &&
    t.expectedHostId === r?.hostId &&
    t.sessionId === r.sessionId &&
    t.actionId === r.actionId &&
    [
      "retracted",
      "takenBack",
      "notSent",
      "queued",
      "accepted",
      "checking",
      "observed",
      "applied",
      "unknown",
    ].includes(r.state)
  );
}
// 只有实时队列页可生成编辑意图。历史回执、重复行和非法状态均不能变成按钮。
export function validQueuePage(page?: OutboxView): page is OutboxView {
  return (
    !!page &&
    typeof page.viewId === "string" &&
    !!page.viewId.trim() &&
    typeof page.revision === "string" &&
    /^(0|[1-9]\d{0,18})$/.test(page.revision) &&
    typeof page.paused === "boolean" &&
    typeof page.waiting === "boolean" &&
    typeof page.canResume === "boolean" &&
    (page.releaseOnly === undefined || typeof page.releaseOnly === "boolean") &&
    page.actionId === undefined &&
    page.draft === undefined &&
    page.kind === undefined &&
    page.itemId === undefined &&
    (page.nextCursor === undefined || (typeof page.nextCursor === "string" && !!page.nextCursor)) &&
    Array.isArray(page.items) &&
    page.items.length <= 100 &&
    page.items.every(
      (row) =>
        typeof row?.itemId === "string" &&
        !!row.itemId &&
        typeof row.summary === "string" &&
        typeof row.editable === "boolean" &&
        (row.recoverable === undefined || typeof row.recoverable === "boolean") &&
        !(row.editable && row.recoverable)
    ) &&
    new Set(page.items.map((row) => row.itemId)).size === page.items.length
  );
}
export function appReplyEnabled(v: ControlView): boolean {
  return (
    consistentOperations(v) &&
    v.form === "app" &&
    !!v.binding &&
    v.phase === "idle" &&
    !v.pending &&
    v.allowed.includes("send")
  );
}

export function cliIntent(v?: ControlView): "send" | "queue" | "manageQueue" | null {
  if (
    typeof v?.binding !== "string" ||
    !v.binding.trim() ||
    !consistentOperations(v) ||
    typeof (v.viewId ?? v.outbox?.viewId) !== "string" ||
    !(v.viewId ?? v.outbox?.viewId)?.trim() ||
    (v.outbox !== undefined && v.viewId !== undefined && v.viewId !== v.outbox.viewId) ||
    v.form !== "cli" ||
    v.pending ||
    !Array.isArray(v.allowed) ||
    (v.phase !== "busy" && v.phase !== "idle")
  )
    return null;
  if (
    v.outbox &&
    (v.outbox.hostId !== v.hostId ||
      v.outbox.sessionId !== v.sessionId ||
      typeof v.outbox.paused !== "boolean" ||
      !Array.isArray(v.outbox.items))
  )
    return null;
  if (v.allowed.includes("manageQueue") && v.outbox) return "manageQueue";
  if (
    v.phase === "busy" ||
    v.outbox?.paused ||
    v.outbox?.waiting ||
    v.outbox?.reason ||
    v.outbox?.items.length
  )
    return v.allowed.includes("queue") ? "queue" : null;
  return v.allowed.includes("send")
    ? "send"
    : v.allowed.includes("queue") && v.outbox
      ? "queue"
      : null;
}

async function request<T>(
  path: string,
  signal: AbortSignal | undefined,
  body?:
    | ActionRequest
    | QueueEdit
    | {
        expectedHostId: string;
        sessionId: string;
        actionId: string;
        kind: "observed" | "notObserved";
      },
  redirect: RequestRedirect = "error",
  trace: AgyTrace = createTrace()
): Promise<T> {
  const response = await fetch("/m/api/v1/antigravity/" + path, {
    signal,
    cache: "no-store",
    credentials: "same-origin",
    redirect,
    headers: {
      ...trace.headers(),
      ...(path.startsWith("view?") ||
      (path === "actions" &&
        (body?.kind === "approve" || body?.kind === "reject") &&
        body.binding.startsWith("d-pretool-"))
        ? { "X-Tuvis-Pretool": "read-file-v1" }
        : {}),
      ...(body ? { "Content-Type": "application/json" } : {}),
    },
    ...(body
      ? {
          method: "POST",
          body: JSON.stringify(body),
        }
      : {}),
  });
  if (path.startsWith("view?")) {
    // 回显仅供诊断。旧服务和代理可能没有回显，仍按原契约处理业务响应。
    let matched = false;
    try {
      matched = response.headers.get("X-Tuvis-Trace")?.toLowerCase() === trace.id;
    } catch {
      // 不保留原始回显或异常。
    }
    trace.responseSeen(matched);
  }
  if (response.type === "opaqueredirect" || response.status === 0) {
    // HTTP 重定向不是传输失败：按响应错误处理，不允许缓存回退。
    throw new ApiError(0, "antigravity-redirect", {});
  }
  if (!response.ok) {
    // 只有配对门的空体 403 表示设备失效。结构化 403（如 target_hidden）只作废当前目标，
    // 必须保留 JSON 数据供调用方区分；代理错误页和无法读取的响应也不能清稿。
    if (response.status === 403) {
      const raw = await response.text().catch(() => undefined);
      if (raw === "") throw new ApiError(403, "antigravity", null);
      let data: Record<string, unknown> = {};
      try {
        const parsed = raw ? JSON.parse(raw) : {};
        if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
          data = parsed as Record<string, unknown>;
        }
      } catch {
        data = {};
      }
      throw new ApiError(403, "antigravity", data);
    }
    throw new ApiError(response.status, "antigravity", {});
  }
  try {
    return await response.json();
  } catch {
    // 解码/协议错误不是传输失败，不得触发缓存回退或当作成功。
    throw new ApiError(response.status, "antigravity-invalid", {});
  }
}
function query(expected_host_id: string, session_id: string) {
  return new URLSearchParams({ expected_host_id, session_id });
}
export function fetchAgyView(host: string, sid: string, signal: AbortSignal, trace?: AgyTrace) {
  return request<ControlView>("view?" + query(host, sid), signal, undefined, "error", trace);
}
export function sendAgy(req: ActionRequest, signal: AbortSignal, trace?: AgyTrace) {
  return request<Receipt>("actions", signal, req, "error", trace);
}
export function fetchAgyOfficial(host: string, signal: AbortSignal, trace?: AgyTrace) {
  return request<{ hostId: string; officialUrl?: string }>(
    "official?expected_host_id=" + encodeURIComponent(host),
    signal,
    undefined,
    "manual",
    trace
  );
}
export function getAgyReceipt(
  host: string,
  sid: string,
  id: string,
  signal: AbortSignal,
  trace?: AgyTrace
) {
  const params = query(host, sid);
  params.set("action_id", id);
  return request<Receipt>("receipt?" + params, signal, undefined, "error", trace);
}
export function revoked(error: unknown) {
  return error instanceof ApiError && error.status === 403 && error.data === null;
}

/** 目标级拒绝（例如看板隐藏卡）：只作废当前目标，不代表设备解除配对。 */
export function targetHidden(error: unknown) {
  return (
    error instanceof ApiError && error.status === 403 && error.data?.reasonCode === "target_hidden"
  );
}

export function restoreDraft(a: Draft, b: Draft, choice: "keep" | "replace" | "append"): Draft {
  if (choice === "keep") return a;
  if (choice === "replace") return b;
  return {
    text: [a.text, b.text].filter(Boolean).join("\n"),
    objectIds: [...new Set([...a.objectIds, ...b.objectIds])],
  };
}
export function editOutbox(edit: QueueEdit, signal: AbortSignal) {
  return request<OutboxView>("outbox", signal, edit);
}
export function getOutbox(
  host: string,
  sid: string,
  signal: AbortSignal,
  queryField: { cursor: string } | { action_id: string }
) {
  const params = query(host, sid);
  for (const [key, value] of Object.entries(queryField)) params.set(key, value);
  return request<OutboxView>("outbox?" + params, signal);
}

// 详情标题和控件共用逐操作资格。独立决定不能赋予普通消息权限。
export function pendingEnabled(
  view: ControlView,
  pending: Pending,
  op: ControlView["allowed"][number]
) {
  if (
    !consistentOperations(view) ||
    !view.viewId ||
    !view.binding?.trim() ||
    view.turn !== pending.turn ||
    !pending.id ||
    !pending.revision ||
    !pending.turn ||
    !view.allowed.includes(op)
  )
    return false;
  if (pending.type === "questions") return op === "answer" && validQuestions(pending.questions);
  if (!Array.isArray(pending.choices) || !pending.choices.includes(op)) return false;
  if (pending.type === "preToolReadFile")
    return (
      view.pending === pending &&
      (view.ticketDeadline === undefined || Date.now() < view.ticketDeadline) &&
      (op === "approve" || op === "reject")
    );
  if (pending.type === "permission") return op === "approve" || op === "reject";
  return (
    pending.type === "plan" &&
    view.form === "cli" &&
    pending.planFullContent === true &&
    typeof pending.planText === "string" &&
    !!pending.planText.trim() &&
    (op === "acceptPlan" || op === "returnPlan")
  );
}

export function modeEnabled(view: ControlView) {
  return (
    consistentOperations(view) &&
    view.form === "cli" &&
    !!view.viewId &&
    !!view.turn &&
    !!view.currentMode?.trim() &&
    view.phase === "idle" &&
    !view.pending &&
    !!view.binding?.trim() &&
    !!view.modeRevision?.trim() &&
    view.allowed.includes("mode") &&
    Array.isArray(view.modes) &&
    view.modes.some((m) => !!m && m !== view.currentMode)
  );
}

export function stopEnabled(view: ControlView, operation: "stop" | "steer" = "stop") {
  const valid = (v: unknown) => typeof v === "string" && /^[a-zA-Z0-9._:-]{1,256}$/.test(v);
  return (
    consistentOperations(view) &&
    view.form === "cli" &&
    !view.pending &&
    view.phase === "busy" &&
    (view.ticketDeadline === undefined || Date.now() < view.ticketDeadline) &&
    valid(view.turn) &&
    valid(view.binding) &&
    valid(view.viewId) &&
    (!view.outbox ||
      (validQueuePage(view.outbox) &&
        view.outbox.hostId === view.hostId &&
        view.outbox.sessionId === view.sessionId &&
        view.outbox.viewId === view.viewId)) &&
    Array.isArray(view.allowed) &&
    view.allowed.includes(operation)
  );
}

export function decisionEnabled(view: ControlView) {
  const p = view.pending;
  return p
    ? view.allowed.some((op) => pendingEnabled(view, p, op))
    : modeEnabled(view) || stopEnabled(view);
}

export async function confirmAgyObserved(
  host: string,
  sid: string,
  actionId: string,
  signal?: AbortSignal,
  kind: "observed" | "notObserved" = "observed",
  trace: AgyTrace = createTrace()
): Promise<Receipt> {
  const receipt = await request<Receipt>(
    "confirm",
    signal,
    {
      expectedHostId: host,
      sessionId: sid,
      actionId,
      kind,
    },
    "error",
    trace
  );
  if (!ownsReceipt({ expectedHostId: host, sessionId: sid, actionId }, receipt, 0, 0)) {
    throw new ApiError(200, "receipt");
  }
  return receipt;
}
