// F05 修复轮 1：全进程「配对代际」（pairing epoch）。
//
// 为什么需要：设备失效（403）或换绑主机时，旧页面/旧组件发起的异步链路可能仍在
// 路上——探针挂起、发送回执迟到、历史页 403 迟到。组件卸载不能作为唯一作废依据
// （Blocker 反例：MessageComposer 的发送在 `probeCardPresence` 后继续执行，旧组件
// 闭包已捕获的 `sessionSend` 会在 B 配对后仍向 B 发请求）。因此每个异步写入口在
// **动作开始时**捕获当前 epoch；每个 await 之后、真正发写请求之前、应用迟到回执
// 之前都用 `isPairingEpochCurrent` 校验；不匹配 = 旧配对的残影，直接作废。
//
// 递增时机（App 单点）：
// - `handleUnpaired`（403/设备失效）立即递增；
// - 每次新配对成功（`onPaired`）递增；
// - 每次主机身份确认（`/host` 指纹首次到达或变化）递增。
//
// 模块级而非 React state：Board / Archive / MessageComposer / 卡片等异步闭包都要
// 同步读到同一个数，且不依赖父层重渲染时序。

let pairingEpoch = 0;
const listeners = new Set<() => void>();

export function subscribePairingEpoch(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** 当前配对代际（只增不减；测试可 reset） */
export function currentPairingEpoch(): number {
  return pairingEpoch;
}

/** 进入新配对代际：返回递增后的值（App 的配对生命周期单点调用） */
export function advancePairingEpoch(): number {
  pairingEpoch += 1;
  for (const listener of [...listeners]) listener();
  return pairingEpoch;
}

/** 某个异步链路开始时捕获的 epoch 是否仍是当前代际 */
export function isPairingEpochCurrent(epochAtStart: number): boolean {
  return pairingEpoch === epochAtStart;
}

/** 测试隔离：重置为 0（生产不调用） */
export function resetPairingEpochForTests(): void {
  pairingEpoch = 0;
}
