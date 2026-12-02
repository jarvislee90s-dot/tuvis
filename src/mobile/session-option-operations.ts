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
const pendingRechecks = new Map<string, { revision: number; fields: string[] }>();
let nextRecheckRevision = 0;
const listeners = new Set<() => void>();
let nextOperationId = 0;
let storeRevision = 0;

function operationKey(sessionId: string, channel: string): string {
  return `${currentPairingEpoch()}|${sessionId}|${channel}`;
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

/** 待核对状态与会话、通道及配对代际共同归属，跨组件挂载保留。 */
export function sessionOptionNeedsRecheck(sessionId: string, channel: string): boolean {
  return pendingRechecks.has(operationKey(sessionId, channel));
}

export function sessionOptionRecheckRevision(
  sessionId: string,
  channel: string
): number | undefined {
  return pendingRechecks.get(operationKey(sessionId, channel))?.revision;
}

export function sessionOptionRecheckFields(sessionId: string, channel: string): readonly string[] {
  return pendingRechecks.get(operationKey(sessionId, channel))?.fields ?? [];
}

export function setSessionOptionNeedsRecheck(
  sessionId: string,
  channel: string,
  epoch: number,
  required: boolean,
  expectedRevision?: number,
  fields: readonly string[] = []
): void {
  if (epoch !== currentPairingEpoch()) return;
  const key = operationKey(sessionId, channel);
  if (required) {
    const previous = pendingRechecks.get(key);
    pendingRechecks.set(key, {
      revision: ++nextRecheckRevision,
      fields: [...new Set([...(previous?.fields ?? []), ...fields])],
    });
  } else {
    if (expectedRevision === undefined || pendingRechecks.get(key)?.revision !== expectedRevision)
      return;
    pendingRechecks.delete(key);
  }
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
