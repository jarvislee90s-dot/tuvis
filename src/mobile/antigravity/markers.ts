import type { Receipt } from "./api";
// 只保存只读查询标识。配对代际是进程内计数，不能用作持久身份。
export const prefix = "tuvis.agy.check.";
const scopeKey = prefix + "scope";
let activeScope: string | undefined;
const markers = new Map<string, string>();
// 与原标记同寿命的本页核对状态。切卡恢复时沿用原时钟和证据，完整刷新仍只凭 ID 查询。
type Tracking = {
  id: string;
  started: number;
  observed: boolean;
  conflict: boolean;
  registered: boolean;
  state: Receipt["state"];
  notFound: boolean;
  checkingConfirmation: boolean;
};
const tracking = new Map<string, Tracking>();
export function actionTracking(key: string, id: string) {
  const previous = tracking.get(key);
  if (previous?.id === id) return previous;
  const next: Tracking = {
    id,
    state: "unknown",
    registered: false,
    conflict: false,
    started: Date.now(),
    observed: false,
    notFound: false,
    checkingConfirmation: false,
  };
  if (recall(key) === id) tracking.set(key, next);
  return next;
}
// 同一标记的所有查看者共用一份不可变快照。旧请求不得更新替换后的标记。
export function readTracking(key: string) {
  const id = recall(key);
  const item = tracking.get(key);
  return item && item.id === id ? item : id;
}
export function updateTracking(
  key: string,
  id: string,
  changes: Partial<Omit<Tracking, "id" | "started">>
) {
  if (recall(key) !== id) return;
  tracking.set(key, { ...actionTracking(key, id), ...changes });
  notify();
}
// 迁移目标不能落盘时，原槽只作持久后备，不在同页重复查询。
const backups = new Map<string, string>();
export function reservedMarker(key: string) {
  return backups.has(key);
}
// 延期记录已落盘，旧槽若无法删除或覆盖，保留到原动作核销时再清理。
export function releaseEditSlot(key: string, id: string) {
  if (!remember(key)) {
    backups.set(key, id);
    notify();
  }
}
export function deferMarker(key: string, destination: string, id: string, value: string) {
  if (remember(destination, value)) {
    releaseEditSlot(key, id);
  } else {
    // 旧值若也无法原地更新，浏览器 setItem 失败不会删除原记录。
    try {
      sessionStorage.setItem(key, value);
    } catch {
      /* 保留原来的核对记录 */
    }
    markers.delete(key);
    unavailable.delete(key);
    backups.set(key, id);
    notify();
  }
}
type ReturnedEdit = { actionId: string; kind: string; itemId?: string; revision: string };
// 仅同页屏蔽已核销的原动作。读失败时保留清理意图，遇到替换值立即放弃。
type Retired = { op: ReturnedEdit; original: boolean };
const retired = new Map<string, Retired[]>();
function retire(
  key: string,
  { actionId, kind, itemId, revision }: ReturnedEdit,
  original: boolean
) {
  const records = retired.get(key) ?? [];
  records.push({ op: { actionId, kind, itemId, revision }, original });
  retired.set(key, records);
}
function matchesRetired(key: string, raw: string) {
  const records = retired.get(key);
  if (!records) return undefined;
  try {
    const stored = JSON.parse(raw);
    return records.find(
      ({ op, original }) =>
        !!op.actionId &&
        !!op.itemId &&
        /^\d+$/.test(op.revision) &&
        (op.kind === "takeBack" || op.kind === "recover") &&
        stored.actionId === op.actionId &&
        stored.kind === op.kind &&
        stored.itemId === op.itemId &&
        stored.revision === op.revision &&
        (stored.deferred === true || (stored.deferred === undefined && original))
    );
  } catch {
    return undefined;
  }
}
export function retryRetired(...keys: string[]) {
  for (const key of keys) {
    if (!retired.has(key)) continue;
    try {
      const raw = sessionStorage.getItem(key);
      const match = raw && matchesRetired(key, raw);
      if (match) {
        // 读到物理副本后，只保留该副本的清理责任。
        retired.set(key, [match]);
        try {
          sessionStorage.removeItem(key);
        } catch {
          sessionStorage.setItem(key, "");
        }
      }
      retired.delete(key);
    } catch {
      /* 下次挂载或操作再试 */
    }
  }
}
export function finishDeferred(key: string, destination: string, op: ReturnedEdit) {
  if (backups.get(key) === op.actionId) {
    backups.delete(key);
    retire(key, op, true);
  }
  retire(destination, op, false);
  for (const slot of [key, destination]) {
    const value = markers.get(slot);
    if (value && matchesRetired(slot, value)) {
      markers.delete(slot);
      unavailable.delete(slot);
    }
  }
  retryRetired(key, destination);
  notify();
}
const listeners = new Set<() => void>();
export function subscribeMarkers(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
function notify() {
  for (const listener of listeners) listener();
}
export function remember(key: string, id?: string) {
  if (tracking.get(key)?.id !== id) tracking.delete(key);
  let persisted = true;
  unavailable.delete(key);
  if (id) markers.set(key, id);
  else markers.delete(key);
  try {
    if (id) {
      storeCheckScope();
      sessionStorage.setItem(key, id);
    } else sessionStorage.removeItem(key);
  } catch {
    persisted = false;
    if (id) unavailable.add(key);
    else {
      try {
        sessionStorage.setItem(key, "");
        persisted = true;
      } catch {
        /* 浏览器拒绝删除与覆盖 */
      }
    }
  }
  notify();
  return persisted;
}
export function recall(key: string) {
  if (backups.has(key)) return undefined;
  try {
    const raw = markers.get(key) ?? sessionStorage.getItem(key) ?? undefined;
    return raw && matchesRetired(key, raw) ? undefined : raw;
  } catch {
    return markers.get(key);
  }
}
/** 当前目标待核对的原动作（键含 viewId；正文暂不可读时据此保留只读核对/人工确认入口）。 */
export function pendingActionFor(host: string, sid: string, form: string) {
  const parse = (key: string, value: string | undefined) => {
    if (!key.startsWith(prefix) || !value) return undefined;
    try {
      const fields = JSON.parse(key.slice(prefix.length));
      if (
        Array.isArray(fields) &&
        fields[0] === host &&
        fields[1] === sid &&
        fields[2] === form &&
        fields[3] === "send" &&
        typeof fields[4] === "string"
      ) {
        return { key, viewId: fields[4] as string, actionId: value };
      }
    } catch {
      /* 非本模块键 */
    }
    return undefined;
  };
  for (const [key, value] of markers) {
    const hit = parse(key, value);
    if (hit) return hit;
  }
  try {
    for (const key of Object.keys(sessionStorage)) {
      const hit = parse(key, sessionStorage.getItem(key) ?? undefined);
      if (hit) return hit;
    }
  } catch {
    /* 存储不可用 */
  }
  return undefined;
}

/** 清除单个已核销标记（成功核对/确认后）。 */
export function forget(key: string) {
  tracking.delete(key);
  markers.delete(key);
  backups.delete(key);
  unavailable.delete(key);
  try {
    sessionStorage.removeItem(key);
  } catch {
    /* 存储不可用 */
  }
  notify();
}

/** 当前目标是否仍有待核对动作（用于正文暂不可读时保留原动作核对入口）。
 * 标记键为 prefix + JSON.stringify([host, sid, form, "send", viewId])，值为动作 ID。 */
export function hasPendingFor(host: string, sid: string, form: string) {
  const matchKey = (key: string) => {
    if (!key.startsWith(prefix)) return false;
    try {
      const fields = JSON.parse(key.slice(prefix.length));
      return (
        Array.isArray(fields) &&
        fields[0] === host &&
        fields[1] === sid &&
        fields[2] === form &&
        fields[3] === "send"
      );
    } catch {
      return false;
    }
  };
  try {
    for (const key of Object.keys(sessionStorage)) {
      if (matchKey(key) && !!sessionStorage.getItem(key)) return true;
    }
  } catch {
    /* 存储不可用 */
  }
  for (const [key, id] of markers) if (!!id && matchKey(key)) return true;
  return false;
}

export function clearAgyMarkers() {
  tracking.clear();
  retired.clear();
  backups.clear();
  unavailable.clear();
  activeScope = undefined;
  markers.clear();
  try {
    for (const key of Object.keys(sessionStorage))
      if (key.startsWith(prefix)) sessionStorage.removeItem(key);
  } catch {
    /* 存储不可用 */
  }
  notify();
}

// 只供清退未决查询标识。原窗换票不换配对，不能用 viewId 代替此字段。
export function confirmCheckScope(scope: unknown) {
  if (typeof scope !== "string" || !/^[0-9a-f]{64}$/.test(scope)) return false;
  let prior = activeScope;
  try {
    prior ??= sessionStorage.getItem(scopeKey) ?? undefined;
  } catch {
    /* 本页仍可隔离 */
  }
  const changed = !!prior && /^[0-9a-f]{64}$/.test(prior) && prior !== scope;
  if (changed) clearAgyMarkers();
  activeScope = scope;
  return changed;
}

export function storeCheckScope() {
  if (activeScope) sessionStorage.setItem(scopeKey, activeScope);
}

const unavailable = new Set<string>();
export function limitedStorage(
  host: string,
  sid: string,
  form: string,
  viewId: string,
  decisionPrefix: string
) {
  for (const kind of ["send", "outbox", "deferred"]) {
    if (unavailable.has(prefix + JSON.stringify([host, sid, form, kind, viewId]))) return true;
  }
  for (const key of unavailable) if (key.startsWith(decisionPrefix + ".")) return true;
  return false;
}
export function checkPersistence(key: string, failed: boolean) {
  if (failed === unavailable.has(key)) return;
  if (failed) unavailable.add(key);
  else unavailable.delete(key);
  notify();
}
