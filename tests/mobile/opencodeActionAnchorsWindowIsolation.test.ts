import { beforeEach, describe, expect, it, vi } from "vitest";
import { anchorGroup, expectedActionIds, storedActionIds } from "./opencodeActionAnchorFixtures";

type AnchorModule = typeof import("@/mobile/opencodeActionAnchors");
const session = "window-isolation-session";
let anchors: AnchorModule;

function addGroup(prefix: string, start: number, count: number, windowIdentity?: string) {
  for (const item of anchorGroup(prefix, start, count, windowIdentity)) {
    anchors.addActionAnchor(session, item, item.at);
  }
}

function ids(windowIdentity?: string) {
  return anchors
    .readActionAnchors(session)
    .filter((item) => item.windowIdentity === windowIdentity)
    .map((item) => item.actionId);
}

function persistedIds(windowIdentity?: string) {
  return storedActionIds(anchors.actionAnchorStorageKey(session), windowIdentity);
}

function expectedIds(prefix: string, start: number, count: number) {
  return expectedActionIds(prefix, start, count);
}

beforeEach(async () => {
  vi.resetModules();
  sessionStorage.clear();
  anchors = await import("@/mobile/opencodeActionAnchors");
});

describe("同一会话的窗口锚点隔离", () => {
  it.each([false, true])("B 窗新增 20 条后保留 A 窗已持久锚（重载：%s）", async (reload) => {
    addGroup("a", 1, 20, "window-a");
    vi.resetModules();
    anchors = await import("@/mobile/opencodeActionAnchors");
    addGroup("b", 101, 20, "window-b");
    if (reload) {
      vi.resetModules();
      anchors = await import("@/mobile/opencodeActionAnchors");
    }

    expect(ids("window-a")).toEqual(expectedIds("a", 0, 20));
    expect(ids("window-b")).toEqual(expectedIds("b", 0, 20));
  });

  it.each([false, true])("各窗口满额后拒绝新增并保留已有锚（重载：%s）", async (reload) => {
    addGroup("a", 1, 20, "window-a");
    addGroup("b", 101, 20, "window-b");
    expect(
      anchors.addActionAnchor(
        session,
        { actionId: "a-20", kind: "answer", targetId: "a-target-20", windowIdentity: "window-a" },
        21
      )
    ).toBe(false);
    expect(
      anchors.addActionAnchor(
        session,
        { actionId: "b-20", kind: "answer", targetId: "b-target-20", windowIdentity: "window-b" },
        121
      )
    ).toBe(false);
    if (reload) {
      vi.resetModules();
      anchors = await import("@/mobile/opencodeActionAnchors");
    }

    expect(persistedIds("window-a")).toEqual(expectedIds("a", 0, 20));
    expect(persistedIds("window-b")).toEqual(expectedIds("b", 0, 20));
  });

  it.each([false, true])("旧无来源锚单独计数且不挤占窗口锚（重载：%s）", async (reload) => {
    addGroup("legacy", 1, 20);
    expect(
      anchors.addActionAnchor(
        session,
        { actionId: "legacy-20", kind: "answer", targetId: "legacy-target-20" },
        21
      )
    ).toBe(false);
    addGroup("a", 101, 20, "window-a");
    addGroup("b", 201, 20, "window-b");
    if (reload) {
      vi.resetModules();
      anchors = await import("@/mobile/opencodeActionAnchors");
    }

    expect(persistedIds()).toEqual(expectedIds("legacy", 0, 20));
    expect(ids("window-a")).toEqual(expectedIds("a", 0, 20));
    expect(ids("window-b")).toEqual(expectedIds("b", 0, 20));
  });
});
