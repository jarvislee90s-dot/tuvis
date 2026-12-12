import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  actionAnchorStorageKey,
  addActionAnchor,
  MAX_ACTION_ANCHORS,
  removeActionAnchor,
  readActionAnchors,
  hasUnresolvedAction,
  resetActionAnchorMemoryForTests,
} from "@/mobile/opencodeActionAnchors";
import { anchorGroup } from "./opencodeActionAnchorFixtures";

const session = "persistence-isolation";
const key = actionAnchorStorageKey(session);
const otherWindowAnchor = {
  actionId: "other-window",
  kind: "send" as const,
  targetId: session,
  at: 100,
  windowIdentity: "window-b",
};

beforeEach(() => {
  resetActionAnchorMemoryForTests();
  sessionStorage.clear();
});

afterEach(() => {
  vi.restoreAllMocks();
  resetActionAnchorMemoryForTests();
  sessionStorage.clear();
});

describe("动作锚持久化隔离", () => {
  it("新增受理锚被同窗较新锚裁剪时不报告持久化成功", () => {
    const existing = anchorGroup("existing", 100, MAX_ACTION_ANCHORS, "window-a", "send").map(
      (item) => ({ ...item, targetId: session })
    );
    sessionStorage.setItem(key, JSON.stringify(existing));

    const persisted = addActionAnchor(
      session,
      { actionId: "accepted", kind: "send", targetId: session, windowIdentity: "window-a" },
      1
    );

    expect(JSON.parse(sessionStorage.getItem(key)!)).toEqual(existing);
    expect(persisted).toBe(false);
  });

  it("新增时读取失败不会覆盖其他窗口的持久锚", () => {
    const original = JSON.stringify([otherWindowAnchor]);
    sessionStorage.setItem(key, original);
    vi.spyOn(Storage.prototype, "getItem").mockImplementationOnce(() => {
      throw new Error("temporary read failure");
    });

    addActionAnchor(
      session,
      { actionId: "new", kind: "send", targetId: session, windowIdentity: "window-a" },
      200
    );

    expect(JSON.parse(sessionStorage.getItem(key)!)).toContainEqual(otherWindowAnchor);
  });

  it("写后校验读取失败时只撤销未派发的新锚，保留其他窗口锚", () => {
    sessionStorage.setItem(key, JSON.stringify([otherWindowAnchor]));
    const getItem = Storage.prototype.getItem;
    const setItem = Storage.prototype.setItem;
    let failVerification = false;
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
      this: Storage,
      storageKey,
      value
    ) {
      setItem.call(this, storageKey, value);
      if (
        storageKey === key &&
        JSON.parse(value).some((item: { actionId: string }) => item.actionId === "new")
      ) {
        failVerification = true;
      }
    });
    vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (this: Storage, storageKey) {
      if (storageKey === key && failVerification) {
        failVerification = false;
        throw new Error("verification read failed");
      }
      return getItem.call(this, storageKey);
    });

    expect(
      addActionAnchor(
        session,
        { actionId: "new", kind: "decide", targetId: "permission", windowIdentity: "window-a" },
        200
      )
    ).toBe(false);
    expect(readActionAnchors(session)).toEqual([otherWindowAnchor]);
    expect(hasUnresolvedAction(session, "decide", "permission", "binding")).toBe(false);
    expect(
      addActionAnchor(
        session,
        { actionId: "retry", kind: "decide", targetId: "permission", windowIdentity: "window-a" },
        201
      )
    ).toBe(true);
  });

  it("写后校验和回滚均失败时保留新锚并显示仍需处理", () => {
    sessionStorage.setItem(key, JSON.stringify([otherWindowAnchor]));
    const getItem = Storage.prototype.getItem;
    const setItem = Storage.prototype.setItem;
    let failVerification = false;
    let rollbackAttempted = false;
    let initialWriteDone = false;
    vi.spyOn(Storage.prototype, "setItem").mockImplementation(function (
      this: Storage,
      storageKey,
      value
    ) {
      if (storageKey === key && initialWriteDone) {
        rollbackAttempted = true;
        throw new Error("rollback failed");
      }
      setItem.call(this, storageKey, value);
      if (storageKey === key) {
        initialWriteDone = true;
        failVerification = true;
      }
    });
    vi.spyOn(Storage.prototype, "getItem").mockImplementation(function (this: Storage, storageKey) {
      if (storageKey === key && failVerification) {
        failVerification = false;
        throw new Error("verification read failed");
      }
      return getItem.call(this, storageKey);
    });

    expect(
      addActionAnchor(
        session,
        { actionId: "new", kind: "decide", targetId: "permission", windowIdentity: "window-a" },
        200
      )
    ).toBe(false);
    expect(rollbackAttempted).toBe(true);
    expect(readActionAnchors(session)).toEqual(
      expect.arrayContaining([otherWindowAnchor, expect.objectContaining({ actionId: "new" })])
    );
    expect(hasUnresolvedAction(session, "decide", "permission", "binding")).toBe(true);
  });

  it("删除内存锚时读取失败不会覆盖其他窗口的持久锚", () => {
    const write = vi.spyOn(Storage.prototype, "setItem").mockImplementationOnce(() => {
      throw new Error("temporary write failure");
    });
    addActionAnchor(
      session,
      { actionId: "memory", kind: "send", targetId: session, windowIdentity: "window-a" },
      200
    );
    write.mockRestore();
    sessionStorage.setItem(key, JSON.stringify([otherWindowAnchor]));
    vi.spyOn(Storage.prototype, "getItem").mockImplementationOnce(() => {
      throw new Error("temporary read failure");
    });

    removeActionAnchor(session, "memory");

    expect(JSON.parse(sessionStorage.getItem(key)!)).toContainEqual(otherWindowAnchor);
  });
});
