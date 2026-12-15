// 会话选项写入的跨组件 owner 与有序回读。
// key 同时包含配对代际、会话和写通道：A→B 换主机/换会话不传递旧 owner。
import { currentPairingEpoch } from "./pairing-epoch";

export const TERMINAL_MODE_OPERATION_CHANNEL = "terminal-mode";
export const ZCODE_OPERATION_CHANNEL = "zcode-control";

export interface SessionOptionOperation {
  id: number;
  sessionId: string;
  channel: string;
  revision: number;
}

export interface SessionOptionReadTicket {
  key: string;
  revision: number;
  ownerId?: number;
  /** 发起时阻挡读的 owner；即使它已 finish，这次旧读也不能倒填。 */
  blockedByOwnerId?: number;
}

interface OperationState {
  revision: number;
  active?: SessionOptionOperation;
}

const states = new Map<string, OperationState>();
/** 待核对锁同时记住**本次提交的目标值**：显式核对必须逐字段比对目标，不能只看
 *  「读到了某个非空值」——宿主返回的旧值/记忆值不得解除未决写。 */
const pendingRechecks = new Map<
  string,
  {
    revision: number;
    fields: string[];
    targets: Record<string, string>;
    relativeFrom: Record<string, string | null>;
    policy: "uncommitted" | "committed" | "unknown" | "legacy";
  }
>();
let nextRecheckRevision = 0;
const listeners = new Set<() => void>();
let nextOperationId = 0;
let storeRevision = 0;

function operationKey(sessionId: string, channel: string): string {
  return `${currentPairingEpoch()}|${sessionId}|${channel}`;
}

/**
 * **C08 / T06 冻结目标键**：未决写按「工具 + 实例 pid」分键（配对代际已在键内）。
 *
 * 同 SID 跨工具或 resume 成新进程后不是同一个原动作——旧未决不得被新目标的核对
 * 清除，新目标也不该继承旧锁。空值 = 旧调用方/无实例证据键（兼容既有手动锁）。
 */
export function sessionOptionTargetKey(parts: {
  agentType?: string | null;
  pid?: number | null;
}): string {
  const tool = typeof parts.agentType === "string" ? parts.agentType.trim() : "";
  const pid =
    parts.pid !== undefined &&
    parts.pid !== null &&
    Number.isSafeInteger(parts.pid) &&
    parts.pid > 0
      ? String(parts.pid)
      : "";
  return `${tool}|${pid}`;
}

function pendingKey(sessionId: string, channel: string, targetKey: string): string {
  return `${operationKey(sessionId, channel)}|${targetKey}`;
}

/** 精确目标的未决记录；没有时回退到无目标的旧键（手工/旧入口兼容）。 */
function findPending(
  sessionId: string,
  channel: string,
  targetKey: string
): {
  key: string;
  record: {
    revision: number;
    fields: string[];
    targets: Record<string, string>;
    relativeFrom: Record<string, string | null>;
    policy: "uncommitted" | "committed" | "unknown" | "legacy";
  };
} | null {
  if (targetKey !== "") {
    const exactKey = pendingKey(sessionId, channel, targetKey);
    const exact = pendingRechecks.get(exactKey);
    if (exact !== undefined) return { key: exactKey, record: exact };
  }
  const legacyKey = pendingKey(sessionId, channel, "");
  const legacy = pendingRechecks.get(legacyKey);
  if (legacy !== undefined) return { key: legacyKey, record: legacy };
  if (targetKey === "") {
    // **旧调用方/旧入口**（不带冻结目标）：该会话/通道任意目标的未决都算「有未决」
    // ——保守阻断，绝不因为目标键升级而看不见已有锁。
    const prefix = `${operationKey(sessionId, channel)}|`;
    for (const [key, record] of pendingRechecks) {
      if (key.startsWith(prefix)) return { key, record };
    }
  }
  return null;
}

function notify(): void {
  storeRevision += 1;
  for (const listener of [...listeners]) listener();
}

export function subscribeSessionOptionOperations(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

export function sessionOptionOperationStoreRevision(): number {
  return storeRevision;
}

/** 待核对状态与会话、通道、配对代际及冻结目标共同归属，跨组件挂载保留。 */
export function sessionOptionNeedsRecheck(
  sessionId: string,
  channel: string,
  targetKey = ""
): boolean {
  return findPending(sessionId, channel, targetKey) !== null;
}

export function sessionOptionRecheckRevision(
  sessionId: string,
  channel: string,
  targetKey = ""
): number | undefined {
  return findPending(sessionId, channel, targetKey)?.record.revision;
}

export function sessionOptionRecheckFields(
  sessionId: string,
  channel: string,
  targetKey = ""
): readonly string[] {
  return findPending(sessionId, channel, targetKey)?.record.fields ?? [];
}

/** 未决字段的提交目标值（键缺省 = 该字段只有「读到非空」要求，旧锁兼容）。 */
export function sessionOptionRecheckTargets(
  sessionId: string,
  channel: string,
  targetKey = ""
): Readonly<Record<string, string>> {
  return findPending(sessionId, channel, targetKey)?.record.targets ?? {};
}

/** 本次核对的解锁策略（P1 复审：ModeBar / SessionOptions 共用）。 */
export function sessionOptionRecheckPolicy(
  sessionId: string,
  channel: string,
  targetKey = ""
): "uncommitted" | "committed" | "unknown" | "legacy" {
  return findPending(sessionId, channel, targetKey)?.record.policy ?? "legacy";
}

export function sessionOptionRecheckRelativeFrom(
  sessionId: string,
  channel: string,
  targetKey = ""
): Readonly<Record<string, string | null>> {
  return findPending(sessionId, channel, targetKey)?.record.relativeFrom ?? {};
}

/** 当前代际下该会话/通道所有未决目标键（含旧目标；用于提示「原实例不可核对」）。 */
export function sessionOptionPendingTargetKeys(sessionId: string, channel: string): string[] {
  const prefix = `${operationKey(sessionId, channel)}|`;
  return [...pendingRechecks.keys()]
    .filter((key) => key.startsWith(prefix))
    .map((key) => key.slice(prefix.length));
}

export function setSessionOptionNeedsRecheck(
  sessionId: string,
  channel: string,
  epoch: number,
  required: boolean,
  expectedRevision?: number,
  fields: readonly string[] = [],
  targets: Readonly<Record<string, string>> = {},
  targetKey = "",
  relativeFrom: Readonly<Record<string, string | null>> = {},
  policy: "uncommitted" | "committed" | "unknown" | "legacy" = "legacy"
): void {
  if (epoch !== currentPairingEpoch()) return;
  if (required) {
    const found = findPending(sessionId, channel, targetKey);
    const key = found?.key ?? pendingKey(sessionId, channel, targetKey);
    const previous = found?.record;
    pendingRechecks.set(key, {
      revision: ++nextRecheckRevision,
      fields: [...new Set([...(previous?.fields ?? []), ...fields])],
      targets: { ...(previous?.targets ?? {}), ...targets },
      relativeFrom: { ...(previous?.relativeFrom ?? {}), ...relativeFrom },
      policy,
    });
  } else {
    const found = findPending(sessionId, channel, targetKey);
    if (!found || expectedRevision === undefined || found.record.revision !== expectedRevision)
      return;
    pendingRechecks.delete(found.key);
  }
  notify();
}

/**
 * **整批结算后的未决**：把该目标的待核对字段**整体替换**为最终仍未确认的集合
 * （不能沿用 union——已独立确认/明确拒绝/未发送的字段不得留在锁里）。空集合 =
 * 没有任何可能已写且未确认的字段，撤销该目标的锁。
 */
export function replaceSessionOptionPending(
  sessionId: string,
  channel: string,
  epoch: number,
  fields: readonly string[],
  targets: Readonly<Record<string, string>> = {},
  targetKey = "",
  relativeFrom: Readonly<Record<string, string | null>> = {},
  policy: "uncommitted" | "committed" | "unknown" | "legacy" = "legacy"
): void {
  if (epoch !== currentPairingEpoch()) return;
  const found = findPending(sessionId, channel, targetKey);
  if (fields.length === 0) {
    if (found === null) return;
    pendingRechecks.delete(found.key);
    notify();
    return;
  }
  const key = found?.key ?? pendingKey(sessionId, channel, targetKey);
  pendingRechecks.set(key, {
    revision: ++nextRecheckRevision,
    fields: [...new Set(fields)],
    targets: { ...targets },
    relativeFrom: { ...relativeFrom },
    policy,
  });
  notify();
}

export function isSessionOptionOperationBusy(sessionId: string, channel: string): boolean {
  return states.get(operationKey(sessionId, channel))?.active !== undefined;
}

export function sessionOptionOperationRevision(sessionId: string, channel: string): number {
  return states.get(operationKey(sessionId, channel))?.revision ?? 0;
}

/** 同会话/通道只允许一个写 owner；第二入口在真正 fetch 前即失败。 */
export function beginSessionOptionOperation(
  sessionId: string,
  channel: string
): SessionOptionOperation | null {
  const key = operationKey(sessionId, channel);
  const current = states.get(key) ?? { revision: 0 };
  if (current.active !== undefined) return null;
  nextOperationId += 1;
  const operation: SessionOptionOperation = {
    id: nextOperationId,
    sessionId,
    channel,
    revision: current.revision + 1,
  };
  states.set(key, { revision: operation.revision, active: operation });
  notify();
  return operation;
}

/** 重复/旧 finish 不清新 owner；revision 不回退。 */
export function finishSessionOptionOperation(operation: SessionOptionOperation): void {
  const key = operationKey(operation.sessionId, operation.channel);
  const current = states.get(key);
  if (current?.active?.id !== operation.id) return;
  states.set(key, { revision: current.revision });
  notify();
}

/**
 * owner 是否仍是该会话/通道的**当前**写主（C08 整批单 owner）。
 *
 * 一次 Apply 从首读前到 finally 只持一个 owner；每次真正 POST 之前必须复核本函数：
 * 若 owner 已被更新的一代顶掉/清理，后续步骤一律不得再写（零写优先于完成整批）。
 */
export function isSessionOptionOperationOwner(operation: SessionOptionOperation): boolean {
  return (
    states.get(operationKey(operation.sessionId, operation.channel))?.active?.id === operation.id
  );
}

/** 读请求记录发起时 revision；owner 自己的写后回读可带 operation 通过。 */
export function beginSessionOptionRead(
  sessionId: string,
  channel: string,
  owner?: SessionOptionOperation
): SessionOptionReadTicket {
  const key = operationKey(sessionId, channel);
  return {
    key,
    revision: states.get(key)?.revision ?? 0,
    ownerId: owner?.id,
    blockedByOwnerId: states.get(key)?.active?.id,
  };
}

/** 一次 Apply 中字段归属的目标身份：会话 + 目标代际 + 配对代际。
 *
 * - `sessionId`：写入与回读必须归属同一会话；
 * - `generation`：目标自身代际（终端通道用配对代际——GET /session-mode 不携带宿主
 *   generation；ZCode 用宿主 `session.generation`）；
 * - `pairingEpoch`：换主机/重配对后旧回执与旧读一律作废。
 */
export interface SessionOptionSettlementTarget {
  sessionId: string;
  generation: number;
  pairingEpoch: number;
}

/** 单字段的有效回执证据。
 *
 * - `status`：`none` = 没拿到写回执（未发出/被丢弃/读到旧代）；`key_sent` = 已投递；
 *   `failed` = 后端明确拒绝（零写）；
 * - `verified`：`key_sent` 时后端/屏读是否已核实到目标值；
 * - `observed`：写后权威回读读到的当前值。`undefined` = 本次没有可用回读；
 *   `null` = 回读成功但该字段/读能力缺失（最多稳态为 accepted，不得 confirmed）。
 */
export interface SessionOptionFieldReceipt {
  status: "none" | "key_sent" | "failed";
  verified?: boolean;
  observed?: string | null;
}

export type SessionOptionFieldSettlement = "confirmed" | "accepted" | "unknown" | "failed";

/**
 * 逐字段结算一次 Apply（C08 / 总纲 §5.(c) 第 9 条）。
 *
 * 规则（顺序即优先级）：
 * 1. 明确拒绝（`failed`）→ `failed`（零写，可如实显示修改失败）；
 * 2. 没有有效回执（`none`）→ `unknown`（不得凭空确认）；
 * 3. 原目标（发起时）与结算时目标逐项相同，任一不同 → `unknown`
 *    ——换会话/换代际的迟到回执不得贴到本次 Apply；
 * 4. 有权威回读：读到值与提交值相同 → `confirmed`；读到非空但不同 → `unknown`
 *    （「返回的正是旧值」不得当成已应用）；回读缺失/无读能力（`null`）→ `accepted`；
 * 5. 无回读：`verified=true` 的明确回执 → `confirmed`，否则 `accepted`（待核对）。
 *
 * `accepted` 与 `unknown` 都要求调用方保留待核对入口；只有 `confirmed` 才能显示
 * 「已生效」。本函数不读时钟、不碰存储，供 SessionOptions 与 ZcodeControlPanel
 * 两处 Apply 共用。
 */
export function settleField(
  original: SessionOptionSettlementTarget | null,
  generation: SessionOptionSettlementTarget | null,
  submitted: string,
  receipt: SessionOptionFieldReceipt
): SessionOptionFieldSettlement {
  if (receipt.status === "failed") return "failed";
  if (receipt.status === "none") return "unknown";
  if (original === null || generation === null) return "unknown";
  if (
    original.sessionId !== generation.sessionId ||
    original.generation !== generation.generation ||
    original.pairingEpoch !== generation.pairingEpoch
  ) {
    return "unknown";
  }
  if (receipt.observed !== undefined) {
    if (receipt.observed === null) return "accepted";
    return receipt.observed === submitted ? "confirmed" : "unknown";
  }
  return receipt.verified === true ? "confirmed" : "accepted";
}

/** 结算状态是否仍需要用户核对（accepted/unknown 都不是已证实）。 */
export function settlementNeedsRecheck(state: SessionOptionFieldSettlement): boolean {
  return state === "accepted" || state === "unknown";
}

export function shouldAcceptSessionOptionRead(ticket: SessionOptionReadTicket): boolean {
  const current = states.get(ticket.key);
  const revision = current?.revision ?? 0;
  // revision 先于 active 判定：即使另一写已在途，发起于更早 revision 的 GET 也已过期，
  // 不能借 active 特判回滚上一次已确认值（G@0 → W1 完成 → W2 active → G 返回）。
  // 唯一宽限：读发出后才出现首个阻挡它的 active owner，且只落后这一代。此时写尚未
  // 确认，新入口的首读可以接管展示；进入下一代或 owner 自己的旧写后读均不在此列。
  const predatesOnlyActiveOwner =
    current?.active !== undefined &&
    ticket.blockedByOwnerId === undefined &&
    revision === ticket.revision + 1;
  if (revision !== ticket.revision && !predatesOnlyActiveOwner) return false;
  // 与当前 revision 一致的读仍可在写在途时落地：既包括 owner 自己的写后回读，
  // 也包括新入口按当前 revision 读取事实。写已结束时，非 owner 的在途旧读不得倒填。
  if (current?.active !== undefined) return true;
  if (ticket.blockedByOwnerId !== undefined && ticket.blockedByOwnerId !== ticket.ownerId) {
    return false;
  }
  return true;
}

/** 测试隔离：生产不调用。 */
export function resetSessionOptionOperationsForTests(): void {
  states.clear();
  pendingRechecks.clear();
  nextRecheckRevision = 0;
  nextOperationId = 0;
  notify();
}
