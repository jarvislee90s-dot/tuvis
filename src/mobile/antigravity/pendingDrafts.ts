import { storeCheckScope, checkPersistence } from "./markers";
import { subscribePairingEpoch } from "../pairing-epoch";
import { hash } from "fast-sha256";
import type { ControlView, Pending, Receipt, ActionRequest } from "./api";

export type PendingDraftAnswer = {
  values: string[];
  freeText: string;
  skip: boolean;
};

export type PendingSlotState = {
  drafts: PendingDraftAnswer[];
  pageIndex: number;
  feedback: string;
  actionId?: string;
  path?: ControlView["steerPath"];
  resultId?: string;
  stopped?: boolean;
  message?: string;
  kind?: ActionRequest["kind"];
  state?: Receipt["state"];
};

// 成功停止仅保留当前配对内的防重键，不占草稿名额。
const turnListeners = new Set<() => void>();
export function subscribeTurnActions(listener: () => void) {
  turnListeners.add(listener);
  return () => {
    turnListeners.delete(listener);
  };
}
const stopResults = new Map<
  string,
  { key: string; actionId: string; state: "applied" | "notSent" }
>();
export function lastStopResult(epoch: number, host: string, sid: string) {
  return stopResults.get(JSON.stringify([epoch, host, sid]));
}
const stopped = new Set<string>();
const slots = new Map<string, PendingSlotState>();
let watching = false;

function watchEpoch() {
  if (watching) return;
  watching = true;
  subscribePairingEpoch(clearPendingDrafts);
}

export function clearPendingDrafts() {
  stopped.clear();
  stopResults.clear();
  slots.clear();
}

export function emptyPendingDraft(): PendingDraftAnswer {
  return { values: [], freeText: "", skip: false };
}

// 固定字段顺序，不把短期票串或原文放入 DOM、日志或持久存储。
export function pendingScopeKey(epoch: number, view: ControlView, p: Pending): string {
  const questions = Array.isArray(p.questions)
    ? p.questions.map((q) => [
        q?.id,
        q?.label,
        q?.values,
        q?.multiple,
        q?.required,
        q?.allowText,
        q?.allowSkip,
      ])
    : [];
  // 执行前等待消失后 viewId 会变化。仅用配对域定位旧动作，原连接、修订与范围仍参与槽摘要。
  const preTool = p.type === "preToolReadFile" && !!view.checkScope;
  const fields = JSON.stringify([
    ...(preTool ? [view.viewId, view.preToolFile] : []),
    p.type,
    p.summary,
    p.choices,
    questions,
    p.planFullContent,
    p.planText,
  ]);
  const content = Array.from(hash(new TextEncoder().encode(fields)), (byte) =>
    byte.toString(16).padStart(2, "0")
  ).join("");
  return JSON.stringify([
    epoch,
    view.hostId,
    view.sessionId,
    preTool ? "pretool-" + view.checkScope : (view.viewId ?? ""),
    p.turn,
    p.id,
    p.revision,
    content,
  ]);
}

export function readPendingSlot(key: string): PendingSlotState | undefined {
  watchEpoch();
  if (stopped.has(key))
    return { kind: "stop", state: "applied", drafts: [], pageIndex: 0, feedback: "" };
  return slots.get(key);
}

export function writePendingSlot(key: string, patch: Partial<PendingSlotState>): PendingSlotState {
  watchEpoch();
  const prev = slots.get(key) ?? {
    drafts: [],
    pageIndex: 0,
    feedback: "",
  };
  const next: PendingSlotState = { ...prev, ...patch };
  if (next.actionId || prev.actionId) saveCheck(key, next, prev.actionId);
  // 已处置内容不再保留。仅淘汰未提交的旧草稿，未核对标记不能被挤掉。
  if (next.state === "applied") {
    next.drafts = [];
    next.feedback = "";
    next.pageIndex = 0;
  }
  if (
    next.kind === "stop" &&
    prev.actionId &&
    !next.actionId &&
    (next.state === "applied" || next.state === "notSent")
  ) {
    const session = JSON.stringify(JSON.parse(key).slice(0, 3));
    stopResults.delete(session);
    stopResults.set(session, { key, actionId: prev.actionId, state: next.state });
    if (stopResults.size > 64) stopResults.delete(stopResults.keys().next().value!);
  }
  if (next.kind === "stop" && next.state === "applied") {
    stopped.add(key);
    slots.delete(key);
    turnListeners.forEach((listener) => listener());
    return next;
  }
  slots.delete(key);
  slots.set(key, next);
  if (next.kind === "stop" || next.kind === "steer")
    turnListeners.forEach((listener) => listener());
  if (!next.actionId && slots.size > 64) {
    const resolved = Array.from(slots).filter(([, slot]) => !slot.actionId);
    for (const [oldKey] of resolved.slice(0, Math.max(0, resolved.length - 64))) {
      slots.delete(oldKey);
    }
  }
  return next;
}

export function modeScopeKey(epoch: number, view: ControlView) {
  return JSON.stringify([
    "mode",
    epoch,
    view.hostId,
    view.sessionId,
    view.viewId,
    view.turn,
    view.modeRevision,
  ]);
}

export function previousActions(
  epoch: number,
  host: string,
  session: string,
  current: Set<string>
) {
  const actions: { key: string; actionId: string; kind?: ActionRequest["kind"] }[] = [];
  for (const [key, slot] of slots) {
    const parts = JSON.parse(key);
    if (parts[0] === "mode") parts.shift();
    if (parts[0] !== epoch || parts[1] !== host || parts[2] !== session || current.has(key))
      continue;
    if (slot.actionId) actions.push({ key, actionId: slot.actionId, kind: slot.kind });
  }
  return actions;
}
export function retireDrafts(epoch: number, host: string, session: string, current: Set<string>) {
  for (const [key, slot] of slots) {
    const parts = JSON.parse(key);
    if (parts[0] === "mode") parts.shift();
    if (parts[0] !== epoch || parts[1] !== host || parts[2] !== session || current.has(key))
      continue;
    if (!slot.actionId) slots.delete(key);
    else
      slots.set(key, {
        drafts: [],
        pageIndex: 0,
        feedback: "",
        actionId: slot.actionId,
        path: slot.path,
        stopped: slot.stopped,
        message: slot.message,
        kind: slot.kind,
        state: slot.state,
      });
  }
}

// 立即回执与手动核对共用同一判据。停止已生效后，不能被缺字段的旧回执抹掉。
export function reconcileSteer(slot: string, receipt: Receipt) {
  const saved = readPendingSlot(slot);
  if (!saved || saved.kind !== "steer" || saved.actionId !== receipt.actionId) return;
  const native = saved.path === "native";
  const stopped = saved.stopped || (!native && receipt.stopState === "applied");
  let message = stopped ? "stopSendUnknown" : "jumpUnknown";
  const valid = native
    ? receipt.stopState === undefined
    : receipt.stopState === "applied" ||
      (!stopped && receipt.stopState === undefined && receipt.state === "notSent");
  if (valid && (receipt.state === "applied" || receipt.state === "notSent")) {
    message =
      receipt.state === "applied"
        ? native
          ? "guided"
          : "jumpSent"
        : stopped
          ? "stoppedUnsent"
          : "jumpRejected";
    writePendingSlot(slot, {
      actionId: undefined,
      resultId: receipt.actionId,
      state: receipt.state,
      stopped,
      message,
    });
  } else writePendingSlot(slot, { state: "unknown", stopped, message });
  return message;
}

export function latestSteer(epoch: number, host: string, session: string) {
  for (const [key, slot] of Array.from(slots).reverse()) {
    if (slot.kind !== "steer") continue;
    const p = JSON.parse(key);
    if (p[0] === epoch && p[1] === host && p[2] === session) return { key, slot };
  }
}

// 未决仍可按原 ID 核对。只让同一物理视图、同一回合的动作互斥。
export function currentDecisions(epoch: number, view: ControlView) {
  return previousActions(epoch, view.hostId, view.sessionId, new Set()).filter(({ key }) => {
    const fields = JSON.parse(key);
    if (fields[0] === "mode") fields.shift();
    if (fields[3] !== view.viewId) return false;
    if (fields[5] === "check") return !!view.turn && fields[7] === digest([view.turn]);
    return fields[4] === view.turn;
  });
}

const checkPrefix = "tuvis.agy.check.decision.";
const uuid = /^[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}$/;
const operations = [
  "stop",
  "steer",
  "approve",
  "reject",
  "answer",
  "returnPlan",
  "acceptPlan",
  "mode",
];
function digest(parts: unknown[]) {
  return Array.from(hash(new TextEncoder().encode(JSON.stringify(parts))), (b) =>
    b.toString(16).padStart(2, "0")
  ).join("");
}
export function checkNamespace(host: string, sid: string, view: string) {
  return checkPrefix + digest([host, sid, view]);
}
function saveCheck(key: string, slot: PendingSlotState, previous?: string) {
  let target: string | undefined;
  try {
    const fields = JSON.parse(key);
    if (fields[0] === "mode") fields.shift();
    const [, host, sid, physical] = fields;
    if (!physical || !host || !sid) return;
    const name = checkNamespace(host, sid, physical);
    if (previous && previous !== slot.actionId && uuid.test(previous)) {
      checkPersistence(name + "." + previous, false);
      sessionStorage.removeItem(name + "." + previous);
      const old = loadChecks(name);
      if (old.some((r) => r[0] === previous)) {
        const rest = old.filter((r) => r[0] !== previous);
        if (rest.length) sessionStorage.setItem(name, JSON.stringify(rest));
        else sessionStorage.removeItem(name);
      }
    }
    if (
      !slot.actionId ||
      !uuid.test(slot.actionId) ||
      !slot.kind ||
      !operations.includes(slot.kind)
    )
      return;
    target = name + "." + slot.actionId;
    if (previous === slot.actionId && loadChecks(target).some((row) => row[0] === previous)) return;
    const row = [slot.actionId, slot.kind, slot.path ?? "", digest(fields.slice(1))];
    if (slot.kind === "steer" && fields[5] === "steer")
      row.push(digest([fields[4]]), digest([fields[7]]));
    storeCheckScope();
    sessionStorage.setItem(target, JSON.stringify([row]));
    checkPersistence(target, false);
    // 新项写入成功后才迁移同 ID，失败仍可从原数组恢复。
    const old = loadChecks(name);
    if (old.some((entry) => entry[0] === slot.actionId)) {
      const rest = old.filter((entry) => entry[0] !== slot.actionId);
      try {
        if (rest.length) sessionStorage.setItem(name, JSON.stringify(rest));
        else sessionStorage.removeItem(name);
      } catch {
        /* 新项已持久化，读取优先采用新项 */
      }
    }
  } catch {
    if (target) checkPersistence(target, true);
  }
}
function loadChecks(name: string): string[][] {
  const raw = sessionStorage.getItem(name);
  if (!raw || raw.length > 16384) return [];
  let rows: unknown;
  try {
    rows = JSON.parse(raw);
  } catch {
    return [];
  }
  if (!Array.isArray(rows) || rows.length > 64) return [];
  const seen = new Set<string>();
  return rows.filter((row) => {
    if (
      !Array.isArray(row) ||
      (row.length !== 4 &&
        !(
          row.length === 6 &&
          row[1] === "steer" &&
          row.slice(4).every((x) => typeof x === "string" && /^[a-f0-9]{64}$/.test(x))
        )) ||
      !row.every((x) => typeof x === "string") ||
      !uuid.test(row[0]) ||
      seen.has(row[0]) ||
      !operations.includes(row[1]) ||
      !(row[1] === "steer" ? ["native", "afterStop"].includes(row[2]) : row[2] === "") ||
      !/^[a-f0-9]{64}$/.test(row[3])
    )
      return false;
    seen.add(row[0]);
    return true;
  });
}
export function restoreChecks(epoch: number, view: ControlView) {
  const { hostId, sessionId, viewId } = view;
  if (
    !["cli", "app"].includes(view.form) ||
    ![hostId, sessionId].every((id) => typeof id === "string" && !!id.trim()) ||
    (view.checkScope !== undefined &&
      (typeof view.checkScope !== "string" || !/^[a-f0-9]{64}$/.test(view.checkScope)))
  )
    return;
  watchEpoch();
  if (view.form === "cli" && view.checkScope)
    restoreForView(epoch, view, "pretool-" + view.checkScope, true);
  if (typeof viewId === "string" && viewId.trim()) restoreForView(epoch, view, viewId, false);
}
function restoreForView(epoch: number, view: ControlView, viewId: string, preTool: boolean) {
  const { hostId, sessionId, turn, pending } = view;
  try {
    // 已核实的 /view 用包含配对与物理目标的 viewId 定位原动作。只读核对不需要写票。
    const name = checkPrefix + digest([hostId, sessionId, viewId]);
    const rows: string[][] = [];
    for (const key of Object.keys(sessionStorage)) {
      if (!key.startsWith(name + ".")) continue;
      const suffix = key.slice(name.length + 1);
      if (!uuid.test(suffix)) continue;
      const entry = loadChecks(key);
      if (entry.length === 1 && entry[0][0] === suffix) rows.push(entry[0]);
    }
    rows.push(...loadChecks(name));
    const known = new Set(Array.from(slots.values(), (s) => s.actionId));
    for (const [id, kind, path, stamp, turnHash, itemHash] of rows) {
      if (preTool && !["approve", "reject"].includes(kind)) continue;
      if (view.form === "app" && !["approve", "reject", "answer"].includes(kind)) continue;
      if (known.has(id)) continue;
      known.add(id);
      // 老标记只有完整槽摘要。仅在当前页能精确重建原槽时恢复互斥，其他只供查询。
      const legacyItem =
        kind === "steer" && !turnHash && turn && Array.isArray(view.outbox?.items)
          ? view.outbox.items.find(
              (item) =>
                digest([
                  hostId,
                  sessionId,
                  viewId,
                  turn,
                  "steer",
                  path,
                  item.itemId,
                  view.outbox?.revision,
                  id,
                ]) === stamp
            )
          : undefined;
      const current = legacyItem
        ? JSON.stringify([
            epoch,
            hostId,
            sessionId,
            viewId,
            turn,
            "steer",
            path,
            legacyItem.itemId,
            view.outbox?.revision,
            id,
          ])
        : kind === "stop"
          ? JSON.stringify([epoch, hostId, sessionId, viewId, turn, "stop"])
          : kind === "mode"
            ? modeScopeKey(epoch, view)
            : pending && kind !== "steer"
              ? pendingScopeKey(epoch, view, pending)
              : undefined;
      const key =
        current &&
        digest(JSON.parse(current).slice(kind === "mode" ? 2 : 1)) === stamp &&
        !slots.has(current)
          ? current
          : JSON.stringify([
              epoch,
              hostId,
              sessionId,
              viewId,
              null,
              "check",
              id,
              turnHash,
              itemHash,
            ]);
      slots.set(key, {
        drafts: [],
        pageIndex: 0,
        feedback: "",
        kind: kind as ActionRequest["kind"],
        actionId: id,
        path: path === "native" || path === "afterStop" ? path : undefined,
        state: "unknown",
      });
    }
  } catch {
    /* 无效或禁用存储仅影响重载恢复 */
  }
}

export function holdsItem(key: string, itemId: string) {
  const fields = JSON.parse(key);
  return fields[5] === "check" ? fields[8] === digest([itemId]) : fields[7] === itemId;
}
