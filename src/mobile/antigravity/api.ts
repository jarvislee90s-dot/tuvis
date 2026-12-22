import { validQuestions } from "./answers";
import { ApiError } from "../api";

export type Target = { expectedHostId: string; sessionId: string; binding: string };
export type Ticket = Target & { actionId: string };
export type Answer = { questionId: string; values: string[]; freeText?: string; skip?: boolean };
export type Pending = {
  id: string;
  revision: string;
  turn: string;
  type: "permission" | "questions" | "plan";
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
    | "unknown";
  reason?: string;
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
  allowed: Array<ActionRequest["kind"] | "queue" | "manageQueue" | "attach">;
  ticketDeadline?: number;
  steerPath?: "native" | "afterStop";
  currentMode?: string;
  modes?: string[];
  modeRevision?: string;
  pending?: Pending;
  outbox?: OutboxView;
  reason?: string;
};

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
  signal: AbortSignal,
  body?: ActionRequest | QueueEdit
): Promise<T> {
  const response = await fetch("/m/api/v1/antigravity/" + path, {
    signal,
    cache: "no-store",
    credentials: "same-origin",
    redirect: "error",
    ...(body
      ? {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body),
        }
      : {}),
  });
  if (!response.ok) {
    // 只有配对门的空体 403 表示设备失效。代理错误页和无法读取的响应均不能清稿。
    const empty = response.status === 403 && (await response.text().catch(() => undefined)) === "";
    throw new ApiError(response.status, "antigravity", empty ? null : {});
  }
  return response.json();
}
function query(expected_host_id: string, session_id: string) {
  return new URLSearchParams({ expected_host_id, session_id });
}
export function fetchAgyView(host: string, sid: string, signal: AbortSignal) {
  return request<ControlView>("view?" + query(host, sid), signal);
}
export function sendAgy(req: ActionRequest, signal: AbortSignal) {
  return request<Receipt>("actions", signal, req);
}
export function getAgyReceipt(host: string, sid: string, id: string, signal: AbortSignal) {
  const params = query(host, sid);
  params.set("action_id", id);
  return request<Receipt>("receipt?" + params, signal);
}
export function revoked(error: unknown) {
  return error instanceof ApiError && error.status === 403 && error.data === null;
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
