import { beforeEach, describe, expect, it } from "vitest";
import {
  boardPreferencesStorageKey,
  createDefaultBoardPreferences,
  loadBoardPreferencesFromAuthority,
  publishBoardMilestone,
  saveBoardPreferenceOperationWithReceipt,
  saveBoardPreferences,
  type BoardPreferences,
} from "@/mobile/board-preferences";

const DB_NAME = "tuvis-board-prefs";
const STORE = "protocol";

interface IdbTestState {
  attempts: unknown[];
  deltaProjectOrder: string[] | null;
  deltaPinTombstoneFloorClock: number;
  deltaPinStates: Record<string, { pinned: boolean; at: number }>;
  checkpoints: Record<string, unknown>;
}

function openDb(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open(DB_NAME, 1);
    request.onupgradeneeded = () => {
      if (!request.result.objectStoreNames.contains(STORE)) request.result.createObjectStore(STORE);
    };
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

async function readState(host: string): Promise<IdbTestState> {
  const db = await openDb();
  return new Promise((resolve, reject) => {
    const tx = db.transaction(STORE, "readonly");
    const request = tx.objectStore(STORE).get(host);
    let result: IdbTestState | undefined;
    request.onsuccess = () => {
      result = request.result as IdbTestState | undefined;
    };
    tx.oncomplete = () => {
      db.close();
      if (result === undefined) reject(new Error("missing IDB host state"));
      else resolve(result);
    };
    tx.onerror = () => reject(tx.error);
  });
}

beforeEach(() => {
  localStorage.clear();
});

describe("N05 legacy base pin suppression across tombstone pruning", () => {
  it("does not resurrect a stale legacy pin after tombstone pruning and retains the base pin", async () => {
    const host = `host-stale-${Math.random().toString(36).slice(2)}`;
    const base = { ...createDefaultBoardPreferences(host), pinned: { "claude:base": 7 } };
    saveBoardPreferences(host, base, localStorage);
    expect(publishBoardMilestone(host, base, localStorage, [], 0, null, []).kind).toBe("published");
    expect(
      await saveBoardPreferenceOperationWithReceipt(host, {
        kind: "pin",
        key: "codex:x",
        pinned: false,
        at: 100,
      })
    ).not.toBeNull();
    for (let index = 0; index < 70; index += 1) {
      expect(
        await saveBoardPreferenceOperationWithReceipt(host, {
          kind: "pin",
          key: `codex:other-${index}`,
          pinned: false,
          at: 200 + index,
        })
      ).not.toBeNull();
    }
    const state = await readState(host);
    expect(state.deltaPinTombstoneFloorClock).toBeGreaterThan(100);
    expect(state.deltaPinStates["codex:x"]).toBeUndefined();
    const id = "000000001e-000001-stale";
    localStorage.setItem(
      `${boardPreferencesStorageKey(host)}:operation:${encodeURIComponent(id)}`,
      JSON.stringify({ id, operation: { kind: "pin", key: "codex:x", pinned: true, at: 50 } })
    );
    const authority = await loadBoardPreferencesFromAuthority(host);
    expect(authority?.preferences.pinned).toEqual({ "claude:base": 7 });
  });

  it("retains base suppression while bounding ordinary tombstones and preserving live state", async () => {
    const host = `host-n05-${Math.random().toString(36).slice(2, 10)}`;
    const base: BoardPreferences = {
      ...createDefaultBoardPreferences(host),
      pinned: { "codex:x": 11, "claude:live-base": 7 },
      projectOrder: ["/a", "/b", "/c"],
    };
    saveBoardPreferences(host, base, localStorage);
    expect(publishBoardMilestone(host, base, localStorage, [], 0, null, []).kind).toBe("published");

    expect(
      await saveBoardPreferenceOperationWithReceipt(host, {
        kind: "pin",
        key: "codex:x",
        pinned: false,
        at: 100,
      })
    ).not.toBeNull();
    expect(
      await saveBoardPreferenceOperationWithReceipt(host, {
        kind: "pin",
        key: "kimi:live-delta",
        pinned: true,
        at: 42,
      })
    ).not.toBeNull();

    const visibleProjectPaths = ["/a", "/b", "/c"];
    expect(
      await saveBoardPreferenceOperationWithReceipt(host, {
        kind: "moveProject",
        movedPath: "/c",
        targetPath: "/a",
        before: true,
        visibleProjectPaths,
      })
    ).not.toBeNull();
    expect(
      await saveBoardPreferenceOperationWithReceipt(host, {
        kind: "moveProject",
        movedPath: "/a",
        targetPath: "/b",
        before: false,
        visibleProjectPaths,
      })
    ).not.toBeNull();

    for (let index = 0; index < 70; index += 1) {
      expect(
        await saveBoardPreferenceOperationWithReceipt(host, {
          kind: "pin",
          key: `codex:history-${index}`,
          pinned: false,
          at: 200 + index,
        })
      ).not.toBeNull();
    }

    const authority = await loadBoardPreferencesFromAuthority(host);
    expect(authority?.preferences.pinned).toEqual({
      "claude:live-base": 7,
      "kimi:live-delta": 42,
    });
    expect(authority?.preferences.pinned).not.toHaveProperty("codex:x");
    expect(authority?.preferences.projectOrder).toEqual(["/c", "/b", "/a"]);

    const state = await readState(host);
    const tombstones = Object.entries(state.deltaPinStates).filter(([, value]) => !value.pinned);
    const ordinaryTombstones = tombstones.filter(([key]) => key.startsWith("codex:history-"));
    expect(state.deltaPinStates["codex:x"]?.pinned).toBe(false);
    expect(tombstones).toHaveLength(65);
    expect(ordinaryTombstones).toHaveLength(64);
    expect(ordinaryTombstones.map(([key]) => key)).not.toContain("codex:history-0");
    expect(Object.keys(state.deltaPinStates)).toHaveLength(66);
    expect(state.deltaProjectOrder).toEqual(["/c", "/b", "/a"]);
    expect(state.attempts.length).toBeLessThanOrEqual(32);
    expect(Object.keys(state.checkpoints).length).toBeLessThanOrEqual(3);
    expect(new TextEncoder().encode(JSON.stringify(state)).length).toBeLessThan(24_000);

    expect(
      JSON.parse(localStorage.getItem(boardPreferencesStorageKey(host)) as string).pinned
    ).toEqual(base.pinned);
  });
});
