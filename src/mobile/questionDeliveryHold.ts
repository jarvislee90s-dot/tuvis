/**
 * 【第十四轮 C2】批量问答「可能已写」防重放闸（按 session + 问卷实例持久化）。
 *
 * 硬约束：
 * 1. **POST 之前**登记；**持久登记失败 → 不得发 POST**。
 * 2. 跨卸载/刷新/重挂保持（localStorage），刷新后未结算记录仍拦。
 * 3. **不提供客户端自行解锁**：只有宿主回执（definitely_unsent / submitted）
 *    才允许删除**本次 attempt 自己的**记录。
 * 4. 【P1】**每条 attempt 一个存储键**：A/B 各写各的键，结构上不可能互相
 *    覆盖；结算按 attemptId 只删自己的键。跨标签的**唯一性判定权在宿主**
 *    （`/session-question/submit-batch` 的原子 attempt 认领），本地记录只负责
 *    「刷新/重挂后仍拦」的持久防重放，不承担排他判定。
 */

const STORAGE_PREFIX = "tuvis.mobile.questionDeliveryHold.v4";

interface HoldRecord {
  fact: "possibly_delivered";
  at: number;
  anchor: string;
  attemptId: string;
}

function scopePrefix(sessionId: string, anchor: string): string {
  return `${STORAGE_PREFIX}:${sessionId}:${anchor}`;
}

function attemptKey(sessionId: string, anchor: string, attemptId: string): string {
  return `${scopePrefix(sessionId, anchor)}:${attemptId}`;
}

// 内存锁：按**完整 attempt 键**保存（同一问卷可并存多条，互不覆盖）。
const memoryLocks = new Map<string, HoldRecord>();

function memoryHeld(sessionId: string, anchor: string): boolean {
  const prefix = `${scopePrefix(sessionId, anchor)}:`;
  for (const k of memoryLocks.keys()) if (k.startsWith(prefix)) return true;
  return false;
}

/** 该问卷作用域下所有持久键（读失败抛错，由调用方保守处理）。 */
function storageKeys(sessionId: string, anchor: string): string[] {
  const prefix = `${scopePrefix(sessionId, anchor)}:`;
  const out: string[] = [];
  for (let i = 0; i < window.localStorage.length; i += 1) {
    const k = window.localStorage.key(i);
    if (k !== null && k.startsWith(prefix)) out.push(k);
  }
  return out;
}

/** 生成一次提交的唯一归属 ID（crypto.randomUUID 缺失时退化为时间+随机）。 */
export function newAttemptId(): string {
  const cryptoObj = globalThis.crypto;
  if (cryptoObj && typeof cryptoObj.randomUUID === "function") {
    return cryptoObj.randomUUID();
  }
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

/**
 * POST **之前**登记本次 attempt 的持久记录（写自己的键，绝不触碰他人）。
 * `registered=false` → 调用方必须零 POST（已存在未结算记录 / 读不明 / 参数缺失）。
 */
export function markDeliveryHoldBeforeSend(
  sessionId: string,
  anchor: string,
  attemptId: string = newAttemptId()
): { durable: boolean; registered: boolean; attemptId: string } {
  if (!sessionId || !anchor) {
    return { durable: false, registered: false, attemptId };
  }
  if (deliveryHoldPresence(sessionId, anchor) !== "clear") {
    return { durable: false, registered: false, attemptId };
  }
  const k = attemptKey(sessionId, anchor, attemptId);
  const record: HoldRecord = { fact: "possibly_delivered", at: Date.now(), anchor, attemptId };
  memoryLocks.set(k, record);
  try {
    window.localStorage.setItem(k, JSON.stringify(record));
    return { durable: true, registered: true, attemptId };
  } catch {
    // 持久失败：内存已登记（同页仍拦），但不 durable → 调用方按保守策略处理。
    return { durable: false, registered: true, attemptId };
  }
}

/** 持久层 hold 的三态探针：存在 / 明确无 / 读不明（不得当成无）。 */
export type HoldPresence = "held" | "clear" | "unknown";

export function deliveryHoldPresence(sessionId: string, anchor: string): HoldPresence {
  if (!sessionId || !anchor) return "unknown";
  try {
    if (memoryHeld(sessionId, anchor)) return "held";
    return storageKeys(sessionId, anchor).length > 0 ? "held" : "clear";
  } catch {
    return "unknown";
  }
}

/** 是否处于 hold（内存优先；读失败保守拦截）。 */
export function isDeliveryHeld(sessionId: string, anchor: string): boolean {
  if (!sessionId || !anchor) return true;
  if (memoryHeld(sessionId, anchor)) return true;
  try {
    return storageKeys(sessionId, anchor).length > 0;
  } catch {
    return true;
  }
}

/**
 * **除指定 attempt 之外**是否还有 hold（本次已写 vs 上一笔待核对的区分口）。
 *
 * - `ownAttemptId = null`：等价 [`isDeliveryHeld`]（本页尚未登记自己的 attempt）；
 * - 读不清/参数缺失：保守按「仍有他人 hold」处理——调用方据此禁用重试，
 *   不得把「读不明」当成「无旧提交」。
 */
export function isDeliveryHeldExcluding(
  sessionId: string,
  anchor: string,
  ownAttemptId: string | null
): boolean {
  if (!sessionId || !anchor) return true;
  if (ownAttemptId === null) return isDeliveryHeld(sessionId, anchor);
  const ownKey = attemptKey(sessionId, anchor, ownAttemptId);
  for (const k of memoryLocks.keys()) {
    if (k !== ownKey && k.startsWith(`${scopePrefix(sessionId, anchor)}:`)) return true;
  }
  try {
    return storageKeys(sessionId, anchor).some((k) => k !== ownKey);
  } catch {
    return true;
  }
}

/** 当前 hold 的归属 attemptId（无 hold → null；读失败 → null，调用方保守）。 */
export function deliveryHoldOwner(sessionId: string, anchor: string): string | null {
  if (!sessionId || !anchor) return null;
  const prefix = `${scopePrefix(sessionId, anchor)}:`;
  for (const [k, rec] of memoryLocks) if (k.startsWith(prefix)) return rec.attemptId;
  try {
    const keys = storageKeys(sessionId, anchor);
    for (const key of keys) {
      const raw = window.localStorage.getItem(key);
      if (!raw) continue;
      const parsed = JSON.parse(raw) as HoldRecord;
      if (parsed?.fact === "possibly_delivered") return parsed.attemptId ?? null;
    }
    return null;
  } catch {
    return null;
  }
}

/**
 * 结算清除：**只删本次 attempt 自己的键**（他人记录结构上不可能被删）。
 * 无 attemptId → 只清内存（不动持久层，避免误清他人）。
 */
export function clearDeliveryHoldSettled(
  sessionId: string,
  anchor: string,
  attemptId?: string
): void {
  if (!sessionId || !anchor) return;
  if (attemptId === undefined) {
    memoryLocks.clear();
    return;
  }
  const k = attemptKey(sessionId, anchor, attemptId);
  memoryLocks.delete(k);
  try {
    window.localStorage.removeItem(k);
    // v3 旧单槽记录属本 attempt 时才清（兼容旧版本留下的键）。
    const legacy = `tuvis.mobile.questionDeliveryHold.v3:${sessionId}:${anchor}`;
    const raw = window.localStorage.getItem(legacy);
    if (raw) {
      const parsed = JSON.parse(raw) as HoldRecord;
      if (parsed?.attemptId === attemptId) window.localStorage.removeItem(legacy);
    }
  } catch {
    /* 删除失败：内存已删；持久残留会在下次读时仍拦（保守） */
  }
}

/** 兼容别名（旧调用点）。 */
export const clearDeliveryHoldDefinitelyUnsent = clearDeliveryHoldSettled;

/**
 * 跨标签提交闸。**权威在宿主**（服务端 attempt 认领）；本函数只提供
 * 「同标签并发不重入」的**尽力**排他：
 *
 * - 有 Web Locks：`ifAvailable` 争取；**忙/异常 → null（拒绝发送）**——
 *   这与「API 缺失」严格区分，绝不把忙当作成功。
 * - 无 Web Locks（局域网 HTTP 非安全上下文）：返回 no-op 释放函数，放行到
 *   宿主闸（先登记后 POST；宿主 side 以 session inflight + 实例锚做原子判定）。
 */
export async function acquireSubmissionLock(
  sessionId: string,
  anchor: string
): Promise<(() => void) | null> {
  const locks = (globalThis.navigator as Navigator | undefined)?.locks;
  if (!locks || typeof locks.request !== "function") {
    // **API 缺失**（普通 HTTP 非安全上下文）：唯一允许委托宿主原子认领的路径。
    return () => {};
  }
  let release: (() => void) | null = null;
  const granted = await new Promise<boolean>((resolve) => {
    void locks
      .request(
        `tuvis.question.submit:${sessionId}:${anchor}`,
        { ifAvailable: true },
        async (lock) => {
          if (!lock) {
            resolve(false);
            return;
          }
          resolve(true);
          await new Promise<void>((done) => {
            release = () => done();
          });
        }
      )
      .catch(() => resolve(false));
  });
  if (!granted || !release) {
    if (release) (release as () => void)();
    // 忙/异常：拒绝（不得当作「无 API 可放行」）。
    return null;
  }
  return () => (release as () => void)();
}

/** 仅测试用：清空内存锁（localStorage.clear() 不覆盖内存）。 */
export function __resetDeliveryHoldMemoryForTests(): void {
  memoryLocks.clear();
}
