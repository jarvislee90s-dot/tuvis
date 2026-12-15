import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  anchor,
  anchorGroup,
  readStoredAnchors,
  windowAnchor,
} from "./opencodeActionAnchorFixtures";

const session = "anchor-test-session";
type AnchorModule = typeof import("@/mobile/opencodeActionAnchors");
let anchors: AnchorModule;

beforeEach(async () => {
  vi.resetModules();
  sessionStorage.clear();
  anchors = await import("@/mobile/opencodeActionAnchors");
});

afterEach(() => {
  vi.restoreAllMocks();
  sessionStorage.clear();
});

describe("OpenCode 动作恢复锚", () => {
  it("合并未满额的内存和存储锚时按时间去重", () => {
    expect(anchors.addActionAnchor(session, anchor("memory", 50), 50)).toBe(true);
    expect(anchors.addActionAnchor(session, anchor("duplicate", 40), 40)).toBe(true);
    const stored = anchorGroup("stored", 1, 18);
    sessionStorage.setItem(
      anchors.actionAnchorStorageKey(session),
      JSON.stringify([anchor("duplicate", 5), ...stored.slice().reverse()])
    );

    expect(anchors.readActionAnchors(session)).toEqual([
      ...stored,
      anchor("duplicate", 40),
      anchor("memory", 50),
    ]);
  });

  it("存储中的未决锚超过限额时拒绝新增并保留存储", () => {
    const seeded = anchorGroup("stored", 1, 21).reverse();
    sessionStorage.setItem(anchors.actionAnchorStorageKey(session), JSON.stringify(seeded));

    expect(anchors.addActionAnchor(session, anchor("new", 50), 50)).toBe(false);

    expect(readStoredAnchors(anchors.actionAnchorStorageKey(session))).toEqual(seeded);
  });

  it("存储失败返回 false 且后续跨窗口写入不会持久化失败的锚", () => {
    const existing = windowAnchor("existing", 1, "window-a");
    expect(anchors.addActionAnchor(session, existing, 1)).toBe(true);
    const write = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new DOMException("quota", "QuotaExceededError");
    });
    expect(anchors.addActionAnchor(session, windowAnchor("failed", 2, "window-a"), 2)).toBe(false);
    write.mockRestore();

    const other = windowAnchor("other", 3, "window-b");
    expect(anchors.addActionAnchor(session, other, 3)).toBe(true);
    expect(readStoredAnchors(anchors.actionAnchorStorageKey(session))).toEqual([existing, other]);
    expect(anchors.hasUnresolvedAction(session, "answer", "target-failed", "binding")).toBe(false);
  });

  it.each(["{}", "null", '"invalid"'])("存储为非数组 %s 时仍显示内存恢复锚", (raw) => {
    anchors.addActionAnchor(session, anchor("memory", 10), 10);
    sessionStorage.setItem(anchors.actionAnchorStorageKey(session), raw);

    expect(anchors.readActionAnchors(session)).toEqual([anchor("memory", 10)]);
  });

  it("删除仅存在内存中的已持久锚时通知对应会话", () => {
    expect(anchors.addActionAnchor(session, anchor("memory", 10), 10)).toBe(true);
    sessionStorage.setItem(anchors.actionAnchorStorageKey(session), "[]");
    const events: string[] = [];
    const listener = (event: Event) =>
      events.push((event as CustomEvent<{ sessionId: string }>).detail.sessionId);
    globalThis.addEventListener(anchors.ACTION_ANCHOR_CHANGED_EVENT, listener);
    try {
      anchors.removeActionAnchor(session, "memory");
      expect(events).toEqual([session]);
      expect(anchors.readActionAnchors(session)).toEqual([]);
    } finally {
      globalThis.removeEventListener(anchors.ACTION_ANCHOR_CHANGED_EVENT, listener);
    }
  });

  it("同窗口已有 20 条未决锚时拒绝持久化第 21 条", () => {
    for (const item of anchorGroup("action", 0, 20, "window-a")) {
      expect(anchors.addActionAnchor(session, item, item.at)).toBe(true);
    }

    expect(anchors.addActionAnchor(session, windowAnchor("action-20", 20, "window-a"), 20)).toBe(
      false
    );
  });

  it("同窗口第 21 条未决锚不能淘汰已持久化的 20 条", () => {
    const existing = anchorGroup("action", 0, 20, "window-a");
    for (const item of existing) {
      expect(anchors.addActionAnchor(session, item, item.at)).toBe(true);
    }

    anchors.addActionAnchor(session, windowAnchor("action-20", 20, "window-a"), 20);

    expect(readStoredAnchors(anchors.actionAnchorStorageKey(session))).toEqual(existing);
  });

  it("一个窗口满额时其他窗口仍可独立持久化锚", () => {
    const existing = anchorGroup("action", 0, 20, "window-a");
    for (const item of existing) {
      expect(anchors.addActionAnchor(session, item, item.at)).toBe(true);
    }
    const other = windowAnchor("other", 20, "window-b");

    expect(anchors.addActionAnchor(session, other, other.at)).toBe(true);
    expect(readStoredAnchors(anchors.actionAnchorStorageKey(session))).toEqual([
      ...existing,
      other,
    ]);
  });

  it("超过显示上限后最旧的内存动作仍保持未决锁", () => {
    for (const item of anchorGroup("action", 0, 21)) {
      anchors.addActionAnchor(session, item, item.at);
    }

    expect(anchors.hasUnresolvedAction(session, "answer", "target-action-0", "binding")).toBe(true);
  });
});
