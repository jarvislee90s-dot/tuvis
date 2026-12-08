import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  __resetDeliveryHoldMemoryForTests,
  clearDeliveryHoldSettled,
  isDeliveryHeld,
  markDeliveryHoldBeforeSend,
} from "../../src/mobile/questionDeliveryHold";

const SID = "sess-1";
const ANCHOR = "anchor-1";

describe("questionDeliveryHold（第十四轮 C2）", () => {
  beforeEach(() => {
    window.localStorage.clear();
  });

  it("POST 前登记 → hold 生效并持久（跨重挂）", () => {
    const r = markDeliveryHoldBeforeSend(SID, ANCHOR);
    expect(r.registered).toBe(true);
    expect(r.durable).toBe(true);
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
  });

  it("参数缺失 → registered=false（调用方不得发 POST）", () => {
    expect(markDeliveryHoldBeforeSend(SID, "").registered).toBe(false);
    expect(markDeliveryHoldBeforeSend("", ANCHOR).registered).toBe(false);
    expect(isDeliveryHeld(SID, "")).toBe(true);
  });

  it("setItem 失败但 getItem 返回 null → 同页仍拦（内存优先）", () => {
    const setSpy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("quota");
    });
    try {
      const r = markDeliveryHoldBeforeSend(SID, ANCHOR);
      expect(r.registered).toBe(true);
      expect(r.durable).toBe(false);
      expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
    } finally {
      setSpy.mockRestore();
    }
  });

  it("读抛错：当前键有内存锁 → 拦；当前键无锁 → 保守拦（不跨键放行）", () => {
    markDeliveryHoldBeforeSend(SID, ANCHOR);
    const getSpy = vi.spyOn(Storage.prototype, "getItem").mockImplementation(() => {
      throw new Error("denied");
    });
    try {
      expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
      // 另一个键：内存无锁 + 读失败 → 仍保守拦（绝不因别的键有锁而放行）
      expect(isDeliveryHeld("other-session", "other-anchor")).toBe(true);
    } finally {
      getSpy.mockRestore();
    }
  });

  it("durable=false 必须由调用方拒绝 POST（返回非 durable）", () => {
    const setSpy = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => {
      throw new Error("quota");
    });
    try {
      const r = markDeliveryHoldBeforeSend(SID, ANCHOR);
      expect(r.registered).toBe(true);
      expect(r.durable).toBe(false);
      // 调用方契约：!durable 即不发 POST（见 QuestionCard 守卫）
    } finally {
      setSpy.mockRestore();
    }
  });

  // 【第十七轮 C1】前端清除以 deliveryStatus 为权威：possibly_delivered 不得被
  // 任何 reason（如 clear_pending）覆盖——由 QuestionCard 的结算条件保证；
  // hold 模块只暴露 clear API，语义上仅服务端 definite/submitted 才会调用。
  it("possibly_delivered 时 hold 在重挂后仍保持（不清）", () => {
    markDeliveryHoldBeforeSend(SID, ANCHOR);
    // 模拟「第一题已写 → 第二题 clear_pending」：调用方不 clear
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
    // 模拟重挂（内存清空、localStorage 保留）——仍拦
    __resetDeliveryHoldMemoryForTests();
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
  });

  it("settled 清除（宿主明确零写/提交成功）后才解除", () => {
    markDeliveryHoldBeforeSend(SID, ANCHOR);
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(true);
    clearDeliveryHoldSettled(SID, ANCHOR);
    expect(isDeliveryHeld(SID, ANCHOR)).toBe(false);
  });

  it("不提供客户端 fresh/settled 自证解锁（模块无该 API）", async () => {
    const mod = await import("../../src/mobile/questionDeliveryHold");
    expect(
      (mod as Record<string, unknown>).releaseDeliveryHoldWithSettledScreen
    ).toBeUndefined();
  });
});
