import { resetAnchorCleanupForTests, trackAnchorCleanup } from "./opencodeAnchorCleanup";
// OpenCode 原生动作的**恢复锚**（G3）：answer / decide 提交一开始就落一条本机会话锚，
// 让「结果未确认」的动作在卡片卸载、页面刷新、换会话再回来之后仍有一个只读核对入口。
//
// 纪律（与 `OpenCodeNativePanel` / `OpenCodeQuestionGroupCard` 的注释同一份）：
// - **只存 id**：`{ actionId, kind, targetId, at }`。答案正文、题干、选项、上下文令牌
//   （`context_token`）、`bindingToken` 一律不得落 storage——恢复只需要能重新读一次动作账本；
// - **按会话分组**：键 = 前缀 + `sessionId`，因此换会话永远读不到另一会话的锚；
// - **有上限**：最多 {@link MAX_ACTION_ANCHORS} 条（保留最新；超出的旧锚由用户显式放弃或
//   账本核对收敛，不无限堆叠）；
// - **永不是正确性依赖**：sessionStorage 在隐私模式/配额/损坏时不可用，读写失败只会退化成
//   「刷新后没有恢复入口」，绝不能让已经发出的动作变成可重发的入口。
//
// 本模块不 fetch、不 React：只做安全读写 + 一条变更事件（供面板在同一页内即时刷新区块）。
// 「动作是否已收敛」的判断属于调用方（`isConclusiveState`）——本模块不猜状态、不删错锚。
/** 锚种类：整组作答 / 审批决定 / 会话停止 / 模式切换 / 撤回待投递项 / 已受理发送。
 *  `send`（N4）只承载**已证受理**的发送（精确 inbox id 命中的 `acknowledged`）：
 *  结果未知的发送仍走单一发送锚（`tuvis.opencodeNative.action.<sessionId>`），
 *  两者语义不同——`send` 锚不锁新意图，只保留只读核对入口。 */
export type OpenCodeActionAnchorKind =
  "answer" | "decide" | "stop" | "set_agent" | "retract" | "send";

/** 一条恢复锚：全部字段都是 id 或时间戳，不含任何正文。 */
export interface OpenCodeActionAnchor {
  actionId: string;
  kind: OpenCodeActionAnchorKind;
  targetId: string;
  at: number;
  windowIdentity?: string;
}

/** 单会话最多保留的锚条数（超出时淘汰最旧的）。 */
export const MAX_ACTION_ANCHORS = 20;

/** 自动重读的最小锚龄：只用于省掉一次「必然 pre-POST 404」的读，**从不构成结论**。
 *
 *  写锚发生在 `POST /opencode/actions` **之前**；在那之后的极短窗口里，账本行可能还没
 *  建立，`GET /actions/{id}` 会短暂 404。自动重读因此跳过更年轻的锚；但 404 在任何
 *  锚龄下都只表示「当前没查到」——锚、锁与 Unknown 一律保留，只有可信的
 *  `not_sent/not_accepted` 结论、账本已定案或用户明确放弃才清锚。 */
export const ANCHOR_AUTO_REREAD_MS = 20_000;

/** 同页内的变更事件（`detail.sessionId`）：面板据此即时重读，不依赖 pending 卡片生命周期。 */
export const ACTION_ANCHOR_CHANGED_EVENT = "tuvis:opencode-action-anchor-changed";

// 只在同页可信代码内传递已获证的动作结论。DOM 变更通知仍只用于重读，不能充当回执。
// 重挂后由当前实例按原窗、会话和原 ID 清展示缓存，旧实例不回填提示或草稿。
type ConclusionListener = (sessionId: string, actionId: string, windowIdentity?: string) => void;
const conclusions = new Set<ConclusionListener>();
export function subscribeActionConclusions(listener: ConclusionListener) {
  conclusions.add(listener);
  return () => {
    conclusions.delete(listener);
  };
}
export function publishActionConclusion(
  sessionId: string,
  actionId: string,
  windowIdentity?: string
) {
  for (const listener of conclusions) listener(sessionId, actionId, windowIdentity);
}

// 绑定只留在进程内；从存储恢复的锚归属未知，必须保守阻止相同操作。
const anchorBindings = new Map<string, string>();
// 终态删除失败的旧副本不能在当前页复活。刷新后仍按原 ID 向账本核对。
const concludedInMemory = new Map<string, Set<string>>();
// 从 F5 恢复的记录没有 pendingInMemory 副本。读失败须维持最近一次完整读取的锁。
const lastReadable = new Map<string, Map<string, OpenCodeActionAnchor>>();
const pendingInMemory = new Map<string, Map<string, OpenCodeActionAnchor>>();

/** 仅用于测试用例之间隔离模块状态，生产运行不可清除未决锁。 */
export function resetActionAnchorMemoryForTests(): void {
  if (import.meta.env.MODE !== "test") return;
  anchorBindings.clear();
  concludedInMemory.clear();
  resetAnchorCleanupForTests();
  pendingInMemory.clear();
  lastReadable.clear();
}

export function rememberActionBinding(actionId: string, binding: string): void {
  anchorBindings.set(actionId, binding);
}

/** 该会话是否存在**与调用方同一窗**的未决同类动作（锁的判据）。
 *
 *  `windowIdentity`（可选）：调用方当前窗口身份（逐窗路径必须传）。
 *  - 调用方有身份：锚的 `windowIdentity` 必须**逐字相等**才可能构成锁定——同 SID 的
 *    另一窗旧锚不锁本窗动作；
 *  - 锚无 `windowIdentity`（历史锚）：不静默当作当前窗锁定。它仍由
 *    {@link readActionAnchors} 作为「来源未知」的恢复/核对入口展示（不猜归属、不补造
 *    身份），但不阻断新窗动作；
 *  - 调用方无身份（非逐窗/旧路径）：保持既有保守语义（不按窗过滤）。
 *
 *  绑定判据不变：进程内记录的真实绑定优先（同窗不同绑定不锁）；重载后绑定未知时
 *  回落调用方绑定——同窗的旧锚因此仍保守阻止同类操作（不重发纪律）。 */
export function findUnresolvedAction(
  sessionId: string,
  kind: OpenCodeActionAnchorKind,
  targetId: string,
  binding: string,
  windowIdentity?: string
): OpenCodeActionAnchor | undefined {
  return [
    ...(pendingInMemory.get(sessionId)?.values() ?? []),
    ...readActionAnchors(sessionId),
  ].find(
    (anchor) =>
      anchor.kind === kind &&
      (kind === "set_agent" || anchor.targetId === targetId) &&
      (windowIdentity === undefined || anchor.windowIdentity === windowIdentity) &&
      (anchorBindings.get(anchor.actionId) ?? binding) === binding
  );
}

export function hasUnresolvedAction(
  sessionId: string,
  kind: OpenCodeActionAnchorKind,
  targetId: string,
  binding: string,
  windowIdentity?: string
): boolean {
  return !!findUnresolvedAction(sessionId, kind, targetId, binding, windowIdentity);
}

/** 该会话的 storage 键（按会话隔离；键本身不含任何凭据）。 */
export function actionAnchorStorageKey(sessionId: string): string {
  return `tuvis.opencodeNative.actionAnchors.${sessionId}`;
}

/** sessionStorage 的安全句柄（不可用/被禁用 → null）。 */
function safeStorage(): Storage | null {
  try {
    return globalThis.sessionStorage ?? null;
  } catch {
    return null;
  }
}

/** 严格形状校验：坏条目丢弃，绝不把可疑对象当成锚继续传播。 */
function normalizeAnchor(raw: unknown): OpenCodeActionAnchor | null {
  if (raw === null || typeof raw !== "object") return null;
  const { actionId, kind, targetId, at, windowIdentity } = raw as {
    actionId?: unknown;
    kind?: unknown;
    targetId?: unknown;
    at?: unknown;
    windowIdentity?: unknown;
  };
  if (typeof actionId !== "string" || actionId === "") return null;
  if (
    kind !== "answer" &&
    kind !== "decide" &&
    kind !== "stop" &&
    kind !== "set_agent" &&
    kind !== "retract" &&
    kind !== "send"
  ) {
    return null;
  }
  if (typeof targetId !== "string" || targetId === "") return null;
  if (typeof at !== "number" || !Number.isFinite(at)) return null;
  if (windowIdentity !== undefined && (typeof windowIdentity !== "string" || windowIdentity === ""))
    return null;
  return { actionId, kind, targetId, at, ...(windowIdentity ? { windowIdentity } : {}) };
}

/** 每个已知窗口和来源未知的旧锚分别限额，避免其他窗口挤掉恢复入口。 */
function capByWindow(anchors: OpenCodeActionAnchor[]): OpenCodeActionAnchor[] {
  const counts = new Map<string | undefined, number>();
  return anchors
    .sort((a, b) => b.at - a.at)
    .filter((anchor) => {
      const count = counts.get(anchor.windowIdentity) ?? 0;
      if (count >= MAX_ACTION_ANCHORS) return false;
      counts.set(anchor.windowIdentity, count + 1);
      return true;
    })
    .sort((a, b) => a.at - b.at);
}

// 清理后的校验读同样是有效快照。先保存它，再通知 UI，避免通知后的下一次读取又失败。
function rememberReadable(sessionId: string, rows: Map<string, OpenCodeActionAnchor>) {
  if (rows.size) lastReadable.set(sessionId, new Map(rows));
  else lastReadable.delete(sessionId);
}

/** 展示与锁判据共用同一组可证记录。只有有效的全量结果才可替换旧快照。 */
export function readActionAnchors(sessionId: string): OpenCodeActionAnchor[] {
  const merged = new Map<string, OpenCodeActionAnchor>();
  let complete = false;
  try {
    const storage = safeStorage();
    if (!storage) throw Error("storage unavailable");
    const raw = storage.getItem(actionAnchorStorageKey(sessionId));
    const parsed: unknown = raw === null ? [] : JSON.parse(raw);
    if (Array.isArray(parsed)) {
      complete = true;
      for (const item of parsed) {
        const anchor = normalizeAnchor(item);
        if (!anchor) complete = false;
        else if (!merged.has(anchor.actionId)) merged.set(anchor.actionId, anchor);
      }
    }
  } catch {
    // 读取中断不是空清单。
  }
  if (complete) {
    rememberReadable(sessionId, merged);
  } else {
    for (const [id, anchor] of lastReadable.get(sessionId) ?? [])
      if (!merged.has(id)) merged.set(id, anchor);
  }
  for (const anchor of pendingInMemory.get(sessionId)?.values() ?? []) {
    merged.set(anchor.actionId, anchor);
  }
  return capByWindow(
    [...merged.values()].filter((item) => !concludedInMemory.get(sessionId)?.has(item.actionId))
  );
}

/** 写前读取必须完整成功，不能用展示层的容错结果覆盖其他窗口。 */
function readWritableAnchors(storage: Storage, sessionId: string): OpenCodeActionAnchor[] {
  const raw = storage.getItem(actionAnchorStorageKey(sessionId));
  const parsed: unknown = raw === null ? [] : JSON.parse(raw);
  if (!Array.isArray(parsed)) throw new Error("invalid anchor list");
  const merged = new Map<string, OpenCodeActionAnchor>();
  for (const item of parsed) {
    const anchor = normalizeAnchor(item);
    if (!anchor) throw new Error("invalid anchor");
    merged.set(anchor.actionId, anchor);
  }
  rememberReadable(sessionId, merged);
  for (const anchor of pendingInMemory.get(sessionId)?.values() ?? [])
    merged.set(anchor.actionId, anchor);
  return [...merged.values()];
}

/** 广播变更（无可用的 window 时静默：模块在纯 node 测试里也能安全调用）。 */
function emitChanged(sessionId: string, localOnly = false): void {
  try {
    const target = globalThis as unknown as {
      dispatchEvent?: (event: Event) => boolean;
      CustomEvent?: typeof CustomEvent;
    };
    if (typeof target.dispatchEvent !== "function") return;
    if (typeof target.CustomEvent !== "function") return;
    target.dispatchEvent(
      new target.CustomEvent(ACTION_ANCHOR_CHANGED_EVENT, { detail: { sessionId, localOnly } })
    );
  } catch {
    /* 事件只是 UI 加速器：派发失败不影响锚本身 */
  }
}

/** 写入/覆盖一条锚（同 actionId 幂等；列表封顶 {@link MAX_ACTION_ANCHORS}）。 */
export function addActionAnchor(
  sessionId: string,
  anchor: {
    actionId: string;
    kind: OpenCodeActionAnchorKind;
    targetId: string;
    windowIdentity?: string;
  },
  now: number = Date.now()
): boolean {
  if (sessionId === "" || anchor.actionId === "" || anchor.targetId === "") return false;
  let pending = pendingInMemory.get(sessionId);
  if (!pending) {
    pending = new Map();
    pendingInMemory.set(sessionId, pending);
  }
  const previous = pending.get(anchor.actionId);
  pending.set(anchor.actionId, { ...anchor, at: now });
  const undoPending = () => {
    if (previous) pending!.set(anchor.actionId, previous);
    else pending!.delete(anchor.actionId);
    if (pending!.size === 0) pendingInMemory.delete(sessionId);
  };
  const storage = safeStorage();
  if (storage === null) {
    undoPending();
    emitChanged(sessionId);
    return false;
  }
  let previousRaw: string | null = null;
  let wrote = false;
  try {
    previousRaw = storage.getItem(actionAnchorStorageKey(sessionId));
    const next = readWritableAnchors(storage, sessionId).filter(
      (item) =>
        item.actionId !== anchor.actionId && !concludedInMemory.get(sessionId)?.has(item.actionId)
    );
    if (
      next.filter((item) => item.windowIdentity === anchor.windowIdentity).length >=
      MAX_ACTION_ANCHORS
    ) {
      undoPending();
      emitChanged(sessionId);
      return false;
    }
    next.push({
      actionId: anchor.actionId,
      kind: anchor.kind,
      targetId: anchor.targetId,
      at: now,
      ...(anchor.windowIdentity ? { windowIdentity: anchor.windowIdentity } : {}),
    });
    const capped = capByWindow(next);
    if (
      !capped.some(
        (item) => item.actionId === anchor.actionId && item.windowIdentity === anchor.windowIdentity
      )
    ) {
      undoPending();
      emitChanged(sessionId);
      return false;
    }
    const serialized = JSON.stringify(capped);
    storage.setItem(actionAnchorStorageKey(sessionId), serialized);
    wrote = true;
    if (storage.getItem(actionAnchorStorageKey(sessionId)) !== serialized)
      throw new Error("anchor unavailable");
    emitChanged(sessionId);
    return true;
  } catch {
    let rolledBack = !wrote;
    if (wrote) {
      try {
        if (previousRaw === null) storage.removeItem(actionAnchorStorageKey(sessionId));
        else storage.setItem(actionAnchorStorageKey(sessionId), previousRaw);
        rolledBack = true;
      } catch {
        // 无法确认回滚时保留内存锁，不能假装该锚不存在。
      }
    }
    if (rolledBack) undoPending();
    emitChanged(sessionId);
    return false;
  }
}

/** 删除一条锚（收敛/账本无此动作/用户显式放弃时调用；不存在则零变更、不发事件）。 */
export function removeActionAnchor(
  sessionId: string,
  actionId: string,
  windowIdentity?: string
): void {
  if (concludedInMemory.get(sessionId)?.has(actionId)) return;
  const storage = safeStorage();
  const memory = pendingInMemory.get(sessionId);
  let anchor = memory?.get(actionId) ?? lastReadable.get(sessionId)?.get(actionId);
  try {
    if (!storage) throw Error("storage unavailable");
    const current = readWritableAnchors(storage, sessionId);
    anchor = current.find((row) => row.actionId === actionId);
    if (!anchor) return;
    const next = current.filter((row) => row.actionId !== actionId);
    const key = actionAnchorStorageKey(sessionId);
    const serialized = next.length ? JSON.stringify(next) : null;
    if (serialized === null) storage.removeItem(key);
    else storage.setItem(key, serialized);
    if (storage.getItem(key) !== serialized) throw Error("cleanup failed");
  } catch {
    const done = concludedInMemory.get(sessionId) ?? new Set<string>();
    done.add(actionId);
    concludedInMemory.set(sessionId, done);
    const scope = anchor?.windowIdentity ?? windowIdentity;
    trackAnchorCleanup("action", sessionId, scope, actionId, () =>
      retryActionCleanup(sessionId, actionId, scope)
    );
  }
  lastReadable.get(sessionId)?.delete(actionId);
  anchorBindings.delete(actionId);
  memory?.delete(actionId);
  if (!memory?.size) pendingInMemory.delete(sessionId);
  publishActionConclusion(sessionId, actionId, anchor?.windowIdentity ?? windowIdentity);
  emitChanged(sessionId);
}
function retryActionCleanup(sessionId: string, actionId: string, windowIdentity?: string) {
  const storage = safeStorage();
  if (!storage) return;
  try {
    const key = actionAnchorStorageKey(sessionId);
    const current = readWritableAnchors(storage, sessionId);
    if (
      current.some(
        (item) =>
          item.actionId === actionId &&
          (!item.windowIdentity || item.windowIdentity === windowIdentity)
      )
    ) {
      const next = current.filter((item) => item.actionId !== actionId);
      if (next.length) storage.setItem(key, JSON.stringify(next));
      else storage.removeItem(key);
      if (readWritableAnchors(storage, sessionId).some((item) => item.actionId === actionId))
        return;
    }
    concludedInMemory.get(sessionId)?.delete(actionId);
    trackAnchorCleanup("action", sessionId, windowIdentity, actionId);
    emitChanged(sessionId, true);
  } catch {
    /* 原动作已经结案，保留本地清理按钮 */
  }
}

// ============================================================
// J2（无本地锚发现）：服务端动作清单的 kind 映射与去重合并——本地锚优先，
// 服务端补充本地缺失项（清空本地锚/新标签页后找回核对入口）。纯函数，不 fetch。
// ============================================================

/** 服务端动作行的 operation（NativeOperation snake_case）→ 锚 kind；无对应形态
 *  （`set_outbox_paused`：暂停不是恢复锚语义）⇒ null（合并时跳过该行，如实申报
 *  不进已受理区）。 */
export function serverOperationToAnchorKind(operation: string): OpenCodeActionAnchorKind | null {
  switch (operation) {
    case "send":
      return "send";
    case "answer":
      return "answer";
    case "decide":
      return "decide";
    case "stop_session":
      return "stop";
    case "set_agent":
      return "set_agent";
    case "retract":
    case "promote_inbox":
    case "prioritize_outbox":
    case "retract_outbox":
    case "rebind_outbox":
      return "retract";
    default:
      return null;
  }
}

/** 服务端动作清单 × 本地锚按 action ID 去重合并：本地锚优先（targetId/绑定语义
 *  更全），服务端补充本地缺失项。无法映射 kind 的行跳过；`at: 0` 使服务端补充行
 *  排在区块顶部（发现性优先）。上限沿用 {@link MAX_ACTION_ANCHORS}（超出截断，
 *  服务端清单仍可按行核对）。 */
export interface OpenCodeRecoveryRow extends OpenCodeActionAnchor {
  ledger?: { state: string; nativeId?: string };
  operation?: string;
}

export function mergeServerActionAnchors(
  local: OpenCodeActionAnchor[],
  server: ReadonlyArray<{
    actionId: string;
    operation: string;
    state?: string;
    nativeId?: string;
  }>
): OpenCodeRecoveryRow[] {
  const discovered = new Map(server.map((row) => [row.actionId, row]));
  const merged: OpenCodeRecoveryRow[] = local.map((anchor) => {
    const row = discovered.get(anchor.actionId);
    discovered.delete(anchor.actionId);
    return row?.state === undefined
      ? anchor
      : {
          ...anchor,
          operation: row.operation,
          ledger: { state: row.state, nativeId: row.nativeId },
        };
  });
  let added = 0;
  for (const row of discovered.values()) {
    if (added >= MAX_ACTION_ANCHORS) break;
    const kind = serverOperationToAnchorKind(row.operation);
    if (kind === null) continue;
    const anchor = { actionId: row.actionId, kind, targetId: "", at: 0 };
    merged.push(
      row.state === undefined
        ? anchor
        : {
            ...anchor,
            operation: row.operation,
            ledger: { state: row.state, nativeId: row.nativeId },
          }
    );
    added += 1;
  }
  return merged;
}
