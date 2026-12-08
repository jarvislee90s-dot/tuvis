/**
 * 【第十三轮 C2】批量问答「可能已写」防重放闸（按 session + 问卷实例持久化）。
 *
 * 约束（复审明确）：
 * 1. **POST 之前**就登记（不是等失败回执）——请求在途/网络中断/页面被杀都可能已写；
 * 2. **localStorage 读写失败也保守禁止重放**（fail-closed：内存态也拦，且不因读不到
 *    就当作无 hold）；
 * 3. 跨组件卸载 / 页面刷新 / 重新挂载都不丢；
 * 4. **只有**「与同一问卷实例绑定、且证明前次发送已结算」的新鲜屏读才能解锁——
 *    不能凭任意 heading/checked 内容解锁。
 *
 * 存储结构（每 session+anchor 一条）：
 *   { fact: "possibly_delivered", at, settled?: true }
 * 解锁条件（全部满足）：
 *   - 调用方传入的 `screen` 与登记的 anchor 实例一致（`instanceMatches`）；
 *   - 该屏是**本次读到的**（fresh=true，由调用方在拿到 GET/poll 响应时置位）；
 *   - 前次发送已结算：`screen` 中**不再**处于「发送中/不确定」形态——由调用方给出
 *     `previousSendSettled=true`（例如 GET 返回了 answerable 的稳定题屏或 review 页，
 *     且本轮无 pending 注入请求）。
 */

const STORAGE_PREFIX = "tuvis.mobile.questionDeliveryHold.v2";

export type DeliveryHoldFact = "possibly_delivered" | "definitely_unsent";

interface HoldRecord {
  fact: DeliveryHoldFact;
  at: number;
  /** 登记时的问卷实例锚（用于解锁时同实例比对） */
  anchor: string;
}

function key(sessionId: string, anchor: string): string {
  return `${STORAGE_PREFIX}:${sessionId}:${anchor}`;
}

// fail-closed：存储不可用时，用内存兜底（同页面生命周期内仍拦截）
const memoryFallback = new Map<string, HoldRecord>();

function readRaw(k: string): { record: HoldRecord | null; storageOk: boolean } {
  try {
    const raw = window.localStorage.getItem(k);
    if (raw === null) return { record: null, storageOk: true };
    const parsed = JSON.parse(raw) as HoldRecord;
    if (!parsed || parsed.fact !== "possibly_delivered") {
      return { record: null, storageOk: true };
    }
    return { record: parsed, storageOk: true };
  } catch {
    // 读失败：不能用「读不到」推断「无 hold」——fail-closed，回退内存；
    // 内存也没有时由调用方保守处理（见 isDeliveryHeldOrUnknown）。
    return { record: memoryFallback.get(k) ?? null, storageOk: false };
  }
}

function writeRaw(k: string, record: HoldRecord): void {
  memoryFallback.set(k, record);
  try {
    window.localStorage.setItem(k, JSON.stringify(record));
  } catch {
    /* 写失败：保持内存拦截（fail-closed），不重试、不忽略 */
  }
}

function removeRaw(k: string): void {
  memoryFallback.delete(k);
  try {
    window.localStorage.removeItem(k);
  } catch {
    /* 删除失败：内存已删；持久层残留会在下次 read 时仍拦截（保守） */
  }
}

/** POST **之前**登记「可能已写」（请求在途/网络异常/被杀都视为可能已写）。 */
export function markDeliveryHoldBeforeSend(
  sessionId: string,
  anchor: string
): void {
  if (!sessionId || !anchor) return;
  writeRaw(key(sessionId, anchor), {
    fact: "possibly_delivered",
    at: Date.now(),
    anchor,
  });
}

/** 确定未写（服务端明确零写回执）才允许清除。 */
export function clearDeliveryHoldDefinitelyUnsent(
  sessionId: string,
  anchor: string
): void {
  if (!sessionId || !anchor) return;
  removeRaw(key(sessionId, anchor));
}

/**
 * 是否处于「可能已写」hold。
 * `storageOk === false` 且无内存记录 → 返回 `true`（**保守**：无法证明无 hold）。
 */
export function isDeliveryHeld(sessionId: string, anchor: string): boolean {
  if (!sessionId || !anchor) return true; // 无实例锚 → 保守拦截
  const k = key(sessionId, anchor);
  const { record, storageOk } = readRaw(k);
  if (record) return true;
  if (!storageOk && memoryFallback.size === 0) {
    // 读取失败且无内存证据 → fail-closed
    return true;
  }
  return false;
}

/**
 * 解锁：**仅**当
 * - `screen` 非空且 `screenAnchor === 登记 anchor`（同一问卷实例）；
 * - `fresh === true`（本次新读到，不是缓存/旧状态）；
 * - `previousSendSettled === true`（调用方已证明前次发送结算：本轮无在途 POST，
 *   且屏面是稳定题屏/Review，而非发送中/不确定态）。
 * 任一不满足 → 保持 hold 并返回 false（保守禁止重放）。
 */
export function releaseDeliveryHoldWithSettledScreen(input: {
  sessionId: string;
  anchor: string;
  screen?: { heading?: string; checked?: unknown; freeText?: unknown } | null;
  screenAnchor?: string | null;
  fresh: boolean;
  previousSendSettled: boolean;
}): boolean {
  const { sessionId, anchor, screen, screenAnchor, fresh, previousSendSettled } = input;
  if (!sessionId || !anchor || !screen || !fresh || !previousSendSettled) return false;
  if (!screenAnchor || screenAnchor !== anchor) return false; // 必须同实例
  const hasObservable =
    (typeof screen.heading === "string" && screen.heading.trim().length > 0) ||
    Array.isArray(screen.checked) ||
    (typeof screen.freeText === "string" && screen.freeText.trim().length > 0);
  if (!hasObservable) return false;
  removeRaw(key(sessionId, anchor));
  return true;
}
