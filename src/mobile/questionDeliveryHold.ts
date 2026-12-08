/**
 * 【第十四轮 C2】批量问答「可能已写」防重放闸（按 session + 问卷实例持久化）。
 *
 * 硬约束（复审明确）：
 * 1. **POST 之前**就登记；**持久登记失败 → 不得发 POST**（返回 false，调用方中止）。
 * 2. **同一键优先内存锁**：`getItem` 正常返回 null 时也先看内存（避免 setItem 失败
 *    后同页丢锁）；读抛错时只看**当前键**的内存记录，不得因别的键有记录而放行。
 * 3. 跨卸载/刷新/重挂保持（localStorage）。
 * 4. **不提供客户端自行解锁**：`fresh`/`previousSendSettled` 这类客户端自证不算
 *    宿主证据——本模块不再接受此类入参。只有宿主（服务端）能给出「同一问卷实例 +
 *    上一次提交已结算」的证据（当前协议未提供该凭据），因此**不自动解除**；
 *    需要用户到终端实际核对后重新加载/由下次明确零写回执结算。
 */

const STORAGE_PREFIX = "tuvis.mobile.questionDeliveryHold.v3";

interface HoldRecord {
  fact: "possibly_delivered";
  at: number;
  anchor: string;
  /**
   * 【T7 P1】本次提交的**唯一归属 ID**。hold 的写入与删除都必须带同一
   * attemptId：只有真正持有该 attempt 的标签页能结算它；别的标签页（旧快照
   * 或 busy 回执）attemptId 不匹配 → 不得删除。
   */
  attemptId: string;
}

function key(sessionId: string, anchor: string): string {
  return `${STORAGE_PREFIX}:${sessionId}:${anchor}`;
}

// 内存锁：**按当前键**判定，绝不跨键放行。不随组件卸载清空（同页重挂仍拦）。
const memoryLocks = new Map<string, HoldRecord>();

/**
 * POST **之前**登记。返回 `true` = 已登记（持久或内存），可发 POST；
 * `false` = 无法登记（参数缺失）→ **调用方必须不发 POST**。
 *
 * 注意：`localStorage.setItem` 失败时仍写内存并返回 `true`（同页可拦），但会
 * 暴露 `storageDurable=false` 供调用方决定是否继续（见 `markBeforeSend`）。
 */
export function markDeliveryHoldBeforeSend(
  sessionId: string,
  anchor: string,
  attemptId: string = newAttemptId()
): { durable: boolean; registered: boolean; attemptId: string } {
  if (!sessionId || !anchor) {
    return { durable: false, registered: false, attemptId };
  }
  const k = key(sessionId, anchor);
  // **不覆盖既有 hold**（跨标签竞态的最小修）：渲染快照可能早于另一标签写入
  // 的 hold；获锁（或降级路径）后若仍存在任何 hold 或读不明，一律拒绝登记，
  // 调用方必须零 POST。避免「B 用旧快照覆盖 A 的 possibly hold」后重放。
  const existing = deliveryHoldPresence(sessionId, anchor);
  if (existing !== "clear") {
    return { durable: false, registered: false, attemptId };
  }
  // 记录覆盖前的原值：认领失败时**原样恢复**，保证先写者（在途请求）的
  // 所有权不因本标签的竞争写入而丢失。
  let previousRaw: string | null;
  try {
    previousRaw = window.localStorage.getItem(k);
  } catch {
    return { durable: false, registered: false, attemptId };
  }

  const record: HoldRecord = {
    fact: "possibly_delivered",
    at: Date.now(),
    anchor,
    attemptId,
  };
  memoryLocks.set(k, record);
  try {
    window.localStorage.setItem(k, JSON.stringify(record));
  } catch {
    // 持久失败：内存已登记（同页仍拦），但不 durable → 由调用方按保守策略处理。
    return { durable: false, registered: true, attemptId };
  }
  // **认领校验（无 Web Locks 的 LAN 场景排他兜底）**：两个标签几乎同时登记时
  // 后写者胜；先写者回读会看到别人的 attemptId → 放弃（零 POST）并恢复原值。
  const owner = deliveryHoldOwner(sessionId, anchor);
  if (owner !== attemptId) {
    try {
      if (previousRaw === null) window.localStorage.removeItem(k);
      else window.localStorage.setItem(k, previousRaw);
    } catch {
      /* 恢复失败：保守保持「有 hold」语义（不删除） */
    }
    const restored = previousRaw ? (JSON.parse(previousRaw) as HoldRecord) : null;
    if (restored) memoryLocks.set(k, restored);
    else memoryLocks.delete(k);
    return { durable: true, registered: false, attemptId };
  }
  return { durable: true, registered: true, attemptId };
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
 * 【T7 P1】**跨标签原子排他**：以 `session+anchor` 命名的 Web Locks 互斥。
 *
 * - 拿到锁才允许发 POST（两个标签页并发提交同一问卷 → 只有一个进入）；
 * - 浏览器不支持 Web Locks 或请求失败 → `null`，调用方必须**不发**（fail-closed）；
 * - 锁只能包住「提交 + 结算」全程，不能在等待回执期间释放（否则 B 可趁 A
 *   在途时进入）。
 *
 * 返回值：获得锁时返回释放函数；未获得返回 null。
 */
export async function acquireSubmissionLock(
  sessionId: string,
  anchor: string
): Promise<(() => void) | null> {
  const locks = (globalThis.navigator as Navigator | undefined)?.locks;
  if (!locks || typeof locks.request !== "function") {
    // **局域网 HTTP 非安全上下文**（http://IP:port/m）没有 Web Locks。不能
    // 直接 fail-closed（那会让所有 LAN 批量问答不可提交），也不能无闸放行：
    // 排他改由「持久 attempt 认领（后写者胜 + 回读校验）」+「宿主会话
    // inflight/delivery_busy」共同承担。此处返回 no-op 释放函数，表示
    // 「本环境没有 Web Locks 层，后续闸门由调用方 claim 与宿主保证」。
    return () => {};
  }
  let release: (() => void) | null = null;
  // `ifAvailable`：持锁者存在时**立即**返回 null（不排队、不等待），调用方
  // fail-closed 零 POST。全部为微任务，不依赖定时器（fake timers 下亦确定）。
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
          // 一直持有直到调用方显式 release（覆盖「登记 hold → POST → 结算」）。
          await new Promise<void>((done) => {
            release = () => done();
          });
        }
      )
      .catch(() => resolve(false));
  });
  if (!granted || !release) {
    if (release) (release as () => void)();
    return null;
  }
  return () => (release as () => void)();
}

/** 读取当前 hold 的归属 attemptId（无 hold → null；读失败 → null 并由调用方保守）。 */
export function deliveryHoldOwner(sessionId: string, anchor: string): string | null {
  if (!sessionId || !anchor) return null;
  const k = key(sessionId, anchor);
  const mem = memoryLocks.get(k);
  if (mem) return mem.attemptId;
  try {
    const raw = window.localStorage.getItem(k);
    if (raw === null) return null;
    const parsed = JSON.parse(raw) as HoldRecord;
    return parsed?.fact === "possibly_delivered" ? (parsed.attemptId ?? null) : null;
  } catch {
    return null;
  }
}

/** 持久层 hold 的三态探针：存在 / 明确无 / 读不明（不得当成无）。 */
export type HoldPresence = "held" | "clear" | "unknown";

export function deliveryHoldPresence(sessionId: string, anchor: string): HoldPresence {
  if (!sessionId || !anchor) return "unknown";
  const k = key(sessionId, anchor);
  if (memoryLocks.has(k)) return "held";
  try {
    const raw = window.localStorage.getItem(k);
    if (raw === null) return "clear";
    const parsed = JSON.parse(raw) as HoldRecord;
    return parsed?.fact === "possibly_delivered" ? "held" : "clear";
  } catch {
    return "unknown";
  }
}

/** 是否处于 hold（**优先内存锁**；读失败只看当前键内存；无键不跨键放行）。 */
export function isDeliveryHeld(sessionId: string, anchor: string): boolean {
  if (!sessionId || !anchor) return true; // 无实例锚 → 保守拦截
  const k = key(sessionId, anchor);
  // 1) 内存锁优先（setItem 失败/读异常都还在）
  if (memoryLocks.has(k)) return true;
  // 2) 持久层
  try {
    const raw = window.localStorage.getItem(k);
    if (raw === null) return false;
    const parsed = JSON.parse(raw) as HoldRecord;
    return parsed?.fact === "possibly_delivered";
  } catch {
    // 读失败：**当前键**无法证明无锁 → 保守拦截（不看别的键的记录）
    return true;
  }
}

/**
 * 结算清除：仅由**宿主明确零写回执**或**已核验提交成功**触发。
 * （不提供客户端 fresh/settled 自证解锁。）
 */
export function clearDeliveryHoldSettled(
  sessionId: string,
  anchor: string,
  attemptId?: string
): void {
  if (!sessionId || !anchor) return;
  const k = key(sessionId, anchor);
  // 【T7 P1】归属校验：给了 attemptId 时，只有 hold 属于该 attempt 才能删除。
  // 别的标签页的 busy/旧快照回执（attemptId 不匹配）绝不能清掉在途请求的锁。
  if (attemptId !== undefined) {
    const owner = deliveryHoldOwner(sessionId, anchor);
    if (owner !== null && owner !== attemptId) return;
  }
  memoryLocks.delete(k);
  try {
    window.localStorage.removeItem(k);
  } catch {
    /* 持久层删除失败：内存已删；持久残留会在下次读时仍拦（保守） */
  }
}

/** 兼容别名（旧调用点）。 */
export const clearDeliveryHoldDefinitelyUnsent = clearDeliveryHoldSettled;

/** 仅测试用：清空内存锁（localStorage.clear() 不覆盖内存）。 */
export function __resetDeliveryHoldMemoryForTests(): void {
  memoryLocks.clear();
}
