// OpenCode 动作恢复锚的共享测试夹具（三个 anchors 用例文件同款定义收拢于此）。
//
// 只构造**纯数据**与读写 sessionStorage 的薄包装：不 import 生产模块的运行时值，
// 因此可被静态导入，也不干扰调用方 `vi.resetModules()` 后重新加载的模块实例。
import type {
  OpenCodeActionAnchor,
  OpenCodeActionAnchorKind,
} from "@/mobile/opencodeActionAnchors";

/** 单条锚：只含 `{ actionId, kind, targetId, at }`，targetId 按 `target-<actionId>`
 *  派生（与各用例原先的手写字面量同形，正文/凭据一律不落）。 */
export function anchor(
  actionId: string,
  at: number,
  kind: OpenCodeActionAnchorKind = "answer"
): OpenCodeActionAnchor {
  return { actionId, kind, targetId: `target-${actionId}`, at };
}

/** 带窗口身份的锚（Windows 逐窗路径；同 actionId 覆盖时以最新 at 为准）。 */
export function windowAnchor(
  actionId: string,
  at: number,
  windowIdentity: string,
  kind: OpenCodeActionAnchorKind = "answer"
): OpenCodeActionAnchor {
  return { ...anchor(actionId, at, kind), windowIdentity };
}

/** 连续生成 count 条锚：`<prefix>-<i>`，at = start + i，targetId = `target-<actionId>`
 *  （与 {@link anchor} 同形）。`windowIdentity` 缺省时生成「来源未知」的历史锚
 *  （无该字段）。 */
export function anchorGroup(
  prefix: string,
  start: number,
  count: number,
  windowIdentity?: string,
  kind: OpenCodeActionAnchorKind = "answer"
): OpenCodeActionAnchor[] {
  return Array.from({ length: count }, (_, i) => {
    const item: OpenCodeActionAnchor = anchor(`${prefix}-${i}`, start + i, kind);
    return windowIdentity === undefined ? item : { ...item, windowIdentity };
  });
}

/** 从锚列表提取 actionId（断言顺序/去重时用）。 */
export function actionIds(items: OpenCodeActionAnchor[]): string[] {
  return items.map((item) => item.actionId);
}

/** 期望的 actionId 序列（与 {@link anchorGroup} 的编号一一对应）。 */
export function expectedActionIds(prefix: string, start: number, count: number): string[] {
  return Array.from({ length: count }, (_, i) => `${prefix}-${start + i}`);
}

/** 读回该键的持久锚；缺失/坏 JSON 直接抛错（测试想暴露的是写入形态，不是容错）。 */
export function readStoredAnchors(key: string): OpenCodeActionAnchor[] {
  return JSON.parse(sessionStorage.getItem(key) ?? "[]") as OpenCodeActionAnchor[];
}

/** 持久锚里属于指定窗口（缺省 = 无 windowIdentity 的历史锚）的 actionId 序列。 */
export function storedActionIds(key: string, windowIdentity?: string): string[] {
  return actionIds(readStoredAnchors(key).filter((item) => item.windowIdentity === windowIdentity));
}
