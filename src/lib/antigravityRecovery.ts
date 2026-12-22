import { useSyncExternalStore } from "react";
import {
  confirmAntigravityMcpManualRecovery,
  listAntigravityMcpManualRecoveries,
  migrateLegacyAntigravityMcpRecoveries,
  notifyAntigravityChanged,
} from "@/lib/api/antigravity";
import type { AntigravityMcpFile } from "@/types/antigravity";
import type { AntigravityMcpManualRecoveryInfo, CleanupWarningInfo } from "./invokeError";

const LEGACY_STORAGE_KEY = "tuvis:ag_mcp_manual_recovery";

interface RecoveryStoreState {
  items: AntigravityMcpManualRecoveryInfo[];
  readFailed: boolean;
  epoch: number;
}

let state: RecoveryStoreState = {
  items: readLegacySessionStorage(),
  readFailed: false,
  epoch: 0,
};
const listeners = new Set<() => void>();

function readLegacySessionStorage(): AntigravityMcpManualRecoveryInfo[] {
  try {
    if (typeof window === "undefined" || !window.sessionStorage) return [];
    const raw = window.sessionStorage.getItem(LEGACY_STORAGE_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? parsed : [];
  } catch {
    return [];
  }
}

function clearLegacySessionStorage() {
  try {
    if (typeof window === "undefined" || !window.sessionStorage) return;
    window.sessionStorage.removeItem(LEGACY_STORAGE_KEY);
  } catch {
    // 忽略浏览器存储异常
  }
}

function emit() {
  for (const l of listeners) l();
}

function mergeUnique(
  base: AntigravityMcpManualRecoveryInfo[],
  incoming: AntigravityMcpManualRecoveryInfo[]
): AntigravityMcpManualRecoveryInfo[] {
  const next = [...base];
  const seen = new Set(next.map((i) => `${i.target}|${i.preserved}|${i.reason}`));
  for (const item of incoming) {
    const key = `${item.target}|${item.preserved}|${item.reason}`;
    if (!seen.has(key)) {
      seen.add(key);
      next.push(item);
    }
  }
  return next;
}

export function addAntigravityMcpRecoveries(items: AntigravityMcpManualRecoveryInfo[]) {
  if (items.length === 0) return;
  const merged = mergeUnique(state.items, items);
  if (merged.length === state.items.length) return;
  state = { ...state, items: merged };
  emit();
}

export function setAntigravityMcpRecoveriesFromBackend(
  items: AntigravityMcpManualRecoveryInfo[],
  readFailed = false
) {
  const legacy = readLegacySessionStorage();
  const nextItems = legacy.length > 0 ? mergeUnique(items, legacy) : items;
  state = {
    ...state,
    items: nextItems,
    readFailed,
  };
  emit();
}

export async function refreshAntigravityMcpRecoveries(): Promise<
  AntigravityMcpManualRecoveryInfo[]
> {
  try {
    const legacy = readLegacySessionStorage();
    const uniqueLegacy = mergeUnique([], legacy);
    let migrationFailed = false;
    if (uniqueLegacy.length > 0) {
      try {
        const migrated = await migrateLegacyAntigravityMcpRecoveries(uniqueLegacy);
        if (Array.isArray(migrated) && migrated.length >= uniqueLegacy.length) {
          clearLegacySessionStorage();
          state = { ...state, items: migrated, readFailed: false };
          emit();
          return migrated;
        }
        migrationFailed = true;
      } catch {
        migrationFailed = true;
      }
    }
    const list = await listAntigravityMcpManualRecoveries();
    if (!Array.isArray(list)) {
      return state.items;
    }
    const merged = legacy.length > 0 ? mergeUnique(list, legacy) : list;
    state = { ...state, items: merged, readFailed: migrationFailed };
    emit();
    return merged;
  } catch {
    // 恢复状态读取失败不能默认放行（I07）：标记 readFailed=true 保持锁定
    state = { ...state, readFailed: true };
    emit();
    return state.items;
  }
}

export async function confirmAndClearAntigravityMcpRecoveries(
  expectedRevision?: string,
  reviewedItems?: AntigravityMcpManualRecoveryInfo[]
): Promise<AntigravityMcpFile> {
  const sourceItems = reviewedItems ?? state.items;
  const keys = sourceItems
    .map((i) => {
      const base = i.recoveryKey || `${i.target}|${i.preserved}|${i.reason}`;
      if (!base) return "";
      if (i.revisionTag || i.createdAt) {
        return `${base}@${i.revisionTag ?? ""}@${i.createdAt ?? ""}`;
      }
      return base;
    })
    .filter(Boolean);
  const latest = await confirmAntigravityMcpManualRecovery(
    expectedRevision,
    keys.length > 0 ? keys : undefined
  );
  clearLegacySessionStorage();
  state = {
    items: Array.isArray(latest?.manualRecoveries) ? latest.manualRecoveries : [],
    readFailed: false,
    epoch: state.epoch + 1,
  };
  emit();
  notifyAntigravityChanged();
  return latest;
}

export function clearAntigravityMcpRecoveries() {
  clearLegacySessionStorage();
  state = {
    items: [],
    readFailed: false,
    epoch: state.epoch + 1,
  };
  emit();
}

export function getAntigravityMcpRecoveries(): AntigravityMcpManualRecoveryInfo[] {
  return state.items;
}

export function getAntigravityMcpRecoveryReadFailed(): boolean {
  return state.readFailed;
}

export function useAntigravityMcpRecoveries(): AntigravityMcpManualRecoveryInfo[] {
  return useSyncExternalStore(
    (cb) => {
      listeners.add(cb);
      return () => listeners.delete(cb);
    },
    () => state.items,
    () => state.items
  );
}

export function useAntigravityMcpRecoveryReadFailed(): boolean {
  return useSyncExternalStore(
    (cb) => {
      listeners.add(cb);
      return () => listeners.delete(cb);
    },
    () => state.readFailed,
    () => state.readFailed
  );
}

export function useAntigravityMcpRecoveryEpoch(): number {
  return useSyncExternalStore(
    (cb) => {
      listeners.add(cb);
      return () => listeners.delete(cb);
    },
    () => state.epoch,
    () => state.epoch
  );
}

export function cleanupWarningKey(w: CleanupWarningInfo): string {
  return `${w.extensionId}|${w.operation}|${w.residuePath}|${w.reason}`;
}

export function mergeCleanupWarnings(
  prev: CleanupWarningInfo[],
  incoming: CleanupWarningInfo[]
): CleanupWarningInfo[] {
  if (incoming.length === 0) return prev;
  const next = [...prev];
  const keyOf = (w: CleanupWarningInfo) =>
    `${w.extensionId}|${w.operation}|${w.residuePath}|${w.reason}|${w.businessCommitted}`;
  const seen = new Set(next.map(keyOf));
  for (const w of incoming) {
    const key = keyOf(w);
    if (!seen.has(key)) {
      seen.add(key);
      next.push(w);
    }
  }
  return next;
}

export function resetAntigravityMcpRecoveriesForTest() {
  clearLegacySessionStorage();
  state = { items: [], readFailed: false, epoch: 0 };
  emit();
}
