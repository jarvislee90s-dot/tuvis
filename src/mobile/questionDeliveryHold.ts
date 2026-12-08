/**
 * 【第十二轮 C2】批量问答「可能已写」防重放闸（按 session + 问卷实例持久化）。
 *
 * 背景：`possibly_delivered` 表示终端可能已收到部分按键/正文。用户此刻在终端看到
 * 「空白」并不能证明可以重发（背压排空失败时旧输入可能仍在等待消费）。因此该闸
 * 必须**跨组件卸载/页面刷新**保守存在，不能只靠本地 `result` 或重新打开卡片清除。
 *
 * 语义：
 * - `mark(sessionId, anchor, fact)`：写入会话+问卷实例维度的 hold，持久化到
 *   localStorage（按主机/会话隔离，避免跨会话污染）。
 * - `isHeld(sessionId, anchor)`：是否有未解除的 hold。
 * - `clearWithFreshScreen(sessionId, anchor, screen)`：**只有新鲜屏读证据**能解除——
 *   调用方必须传入刚读到的屏快照（例如 GET 返回的 `screen`）；无屏证据时返回 false
 *   且保持 hold（保守禁止）。
 */

const STORAGE_PREFIX = "tuvis.mobile.questionDeliveryHold.v1";

export type DeliveryHoldFact = "possibly_delivered" | "definitely_unsent";

function key(sessionId: string, anchor: string): string {
  return `${STORAGE_PREFIX}:${sessionId}:${anchor}`;
}

function safeGet(k: string): string | null {
  try {
    return window.localStorage.getItem(k);
  } catch {
    return null;
  }
}

function safeSet(k: string, v: string): void {
  try {
    window.localStorage.setItem(k, v);
  } catch {
    /* 存储不可用 → 仅本次内存态；不影响保守拦截（调用方每次都查持久层） */
  }
}

/** 标记 hold。仅 `possibly_delivered` 需要 hold；`definitely_unsent` 清除。 */
export function markDeliveryHold(
  sessionId: string,
  anchor: string,
  fact: DeliveryHoldFact
): void {
  if (!sessionId || !anchor) return;
  const k = key(sessionId, anchor);
  if (fact === "definitely_unsent") {
    try {
      window.localStorage.removeItem(k);
    } catch {
      /* ignore */
    }
    return;
  }
  safeSet(k, JSON.stringify({ fact, at: Date.now() }));
}

/** 该会话+问卷实例是否处于「可能已写」hold（跨刷新/重挂均生效）。 */
export function isDeliveryHeld(sessionId: string, anchor: string): boolean {
  if (!sessionId || !anchor) return false;
  return safeGet(key(sessionId, anchor)) !== null;
}

/**
 * 仅当**新鲜屏读证据**（`screen` 非空且有可观察内容）与当前实例对位时解除 hold。
 * 无屏证据 → false 且保持 hold（保守：不能靠用户勾选/重开页面解除）。
 */
export function clearDeliveryHoldWithFreshScreen(
  sessionId: string,
  anchor: string,
  screen: { heading?: string; checked?: unknown; freeText?: unknown } | null | undefined
): boolean {
  if (!sessionId || !anchor) return false;
  if (!screen) return false; // 无新鲜屏证据 → 保守保持
  const hasObservable =
    (typeof screen.heading === "string" && screen.heading.trim().length > 0) ||
    Array.isArray(screen.checked) ||
    (typeof screen.freeText === "string" && screen.freeText.length > 0);
  if (!hasObservable) return false;
  try {
    window.localStorage.removeItem(key(sessionId, anchor));
  } catch {
    return false;
  }
  return true;
}
