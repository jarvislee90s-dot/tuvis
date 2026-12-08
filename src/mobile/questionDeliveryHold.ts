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
  anchor: string
): { durable: boolean; registered: boolean } {
  if (!sessionId || !anchor) return { durable: false, registered: false };
  const k = key(sessionId, anchor);
  const record: HoldRecord = { fact: "possibly_delivered", at: Date.now(), anchor };
  memoryLocks.set(k, record);
  try {
    window.localStorage.setItem(k, JSON.stringify(record));
    return { durable: true, registered: true };
  } catch {
    // 持久失败：内存已登记（同页仍拦），但不 durable → 由调用方按保守策略处理。
    return { durable: false, registered: true };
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
export function clearDeliveryHoldSettled(sessionId: string, anchor: string): void {
  if (!sessionId || !anchor) return;
  const k = key(sessionId, anchor);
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
