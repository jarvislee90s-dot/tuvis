import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  clearDeliveryHoldDefinitelyUnsent,
  isDeliveryHeld,
  markDeliveryHoldBeforeSend,
  releaseDeliveryHoldWithSettledScreen,
} from "../../src/mobile/questionDeliveryHold";

const SID = "sess-1";
const ANCHOR = "anchor-1";

describe("questionDeliveryHold（第十二/十三轮 C2）", () => {
  beforeEach(() => {
    window.localStorage.clear();
  });

  it("POST 前登记 → 处于 hold（跨重挂/刷新持久）", () => {
    markDeliveryHoldBeforeSend(SID, ANCHOR);
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
    // 模拟重挂/刷新：仅 localStorage 存在，重新查询仍拦
    expect(window.localStorage.getItem("tuvis.mobile.questionDeliveryHold.v2:" + SID + ":" + ANCHOR)).toBeTruthy();
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
  });

  it("网络异常（无回执）不清除 hold", () => {
    markDeliveryHoldBeforeSend(SID, ANCHOR);
    // 不发 clear（模拟请求中断）
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
  });

  it("localStorage 读写失败 → fail-closed（仍拦截）", () => {
    const getSpy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("storage denied");
    });
    const setSpy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("storage denied");
    });
    try {
      markDeliveryHoldBeforeSend("sess-x", "anchor-x");
      expect(isDeliveryHeld("sess-x", "anchor-x")).toBe(true);
    } finally {
      getSpy.mockRestore();
      setSpy.mockRestore();
    }
  });

  it("仅明确零写回执才清除", () => {
    markDeliveryHoldBeforeSend(SID, ANCHOR);
    clearDeliveryHoldDefinitelyUnsent(SID, ANCHOR);
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(false);
  });

  it("任意 heading/checked 且非结算/异实例 → 不得解锁", () => {
    markDeliveryHoldBeforeSend(SID, ANCHOR);
    const screen = { heading: "Something", checked: [true] };
    // 异实例
    expect(
      releaseDeliveryHoldWithSettledScreen({
        sessionId: SID,
        anchor: ANCHOR,
        screen,
        screenAnchor: "other-anchor",
        fresh: true,
        previousSendSettled: true,
      })
    ).toBe(false);
    // 非新鲜
    expect(
      releaseDeliveryHoldWithSettledScreen({
        sessionId: SID,
        anchor: ANCHOR,
        screen,
        screenAnchor: ANCHOR,
        fresh: false,
        previousSendSettled: true,
      })
    ).toBe(false);
    // 前次发送未结算
    expect(
      releaseDeliveryHoldWithSettledScreen({
        sessionId: SID,
        anchor: ANCHOR,
        screen,
        screenAnchor: ANCHOR,
        fresh: true,
        previousSendSettled: false,
      })
    ).toBe(false);
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
  });

  it("同实例 + 新鲜 + 已结算 → 解锁", () => {
    markDeliveryHoldBeforeSend(SID, ANCHOR);
    const ok = releaseDeliveryHoldWithSettledScreen({
      sessionId: SID,
      anchor: ANCHOR,
      screen: { heading: "Which one?", checked: [false] },
      screenAnchor: ANCHOR,
      fresh: true,
      previousSendSettled: true,
    });
    expect(ok).toBe(true);
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(false);
  });

  it("无实例锚 → 保守拦截", () => {
    expect(isDeliveryHeld(SID, "")).toBe(true);
  });
});
