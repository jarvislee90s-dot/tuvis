// 已获正式结论的动作，清理本机存储失败时只重试删除该 ID，不再请求业务端点。
// 重试函数只捕获原始键和动作 ID，不能引用组件状态或旧存储快照。
import { useSyncExternalStore } from "react";

type CleanupKind = "send" | "action" | "control";
interface PendingCleanup {
  kind: CleanupKind;
  sessionId: string;
  windowIdentity?: string;
  retry: () => void;
}
const pending = new Map<string, PendingCleanup>();
const listeners = new Set<() => void>();
let version = 0;
function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
function snapshot() {
  return version;
}
export function trackAnchorCleanup(
  kind: CleanupKind,
  sessionId: string,
  windowIdentity: string | undefined,
  id: string,
  retry?: () => void
) {
  const key = JSON.stringify([kind, sessionId, windowIdentity, id]);
  if (retry) {
    if (pending.has(key)) return;
    pending.set(key, { kind, sessionId, windowIdentity, retry });
  } else if (!pending.delete(key)) return;
  version++;
  listeners.forEach((listener) => listener());
}
export function useAnchorCleanup(sessionId: string, windowIdentity?: string) {
  useSyncExternalStore(subscribe, snapshot);
  const local = [...pending.values()].filter(
    (entry) =>
      entry.sessionId === sessionId &&
      (!entry.windowIdentity || entry.windowIdentity === windowIdentity)
  );
  return {
    retryCleanup: local.length ? () => local.forEach((entry) => entry.retry()) : null,
    sendCleanupPending: local.some(
      (entry) => entry.kind === "send" && entry.windowIdentity === windowIdentity
    ),
  };
}
export function resetAnchorCleanupForTests() {
  if (import.meta.env.MODE === "test") pending.clear();
}
